//! The tool execution pipeline: lookup, policy gate, budget, lifecycle, outcome.

use std::sync::{Arc, Mutex};

use ee_agent_acp_server::{ClientBridge, UpdateSink, UpdateSinkError};
use ee_agent_protocol::{ContentBlock, TextContent, ToolCallContent, ToolKind};
use tokio::sync::watch;

use crate::budget::BudgetTracker;
use crate::config::OrchestratorConfig;
use crate::decision_log::DecisionLog;
use crate::error::OrchestratorError;
use crate::events::{EventRecorder, OrchestratorEvent};
use crate::model::ModelMessage;
use crate::policy::{PolicyContext, PolicyEngine};
use crate::tasks::TaskNode;
use crate::tool_cache::{ToolResultCache, affected_paths, cache_key, path_argument};
use crate::tools::definition::{
    SideEffectClass, TerminalWaitLimits, ToolCallContext, ToolDefinition, ToolErrorKind,
    ToolIntent, ToolResult,
};
use crate::tools::registry::ToolRegistry;

/// Executes one tool intent end to end: lookup, argument validation, policy
/// gate, budget reservation, update lifecycle, bounded run, and outcome
/// update.  Returns the normalized [`ToolResult`] for the transcript, or a
/// loop-stopping error on cancellation and budget exhaustion.
#[derive(Clone)]
pub struct ToolExecutor {
    config: OrchestratorConfig,
    tools: Arc<Mutex<ToolRegistry>>,
    budget: Arc<Mutex<BudgetTracker>>,
    policy: PolicyEngine,
    depth: usize,
    events: EventRecorder,
    cache: Option<Arc<Mutex<ToolResultCache>>>,
    model_id: Option<String>,
    background_jobs: Option<crate::background_jobs::SharedBackgroundJobs>,
    workspace_remap: Option<Arc<crate::workspace_isolation::WorkspacePathRemap>>,
    approval_classifier: Option<Arc<crate::approval_classifier::ApprovalClassifier>>,
    decisions: Option<Arc<Mutex<DecisionLog>>>,
}

impl ToolExecutor {
    /// Creates an executor sharing the runtime's stores, evaluating policy at
    /// the given subagent depth and recording tool lifecycle events.
    #[must_use]
    pub fn new(
        config: OrchestratorConfig,
        tools: Arc<Mutex<ToolRegistry>>,
        budget: Arc<Mutex<BudgetTracker>>,
        policy: PolicyEngine,
        depth: usize,
        events: EventRecorder,
    ) -> Self {
        Self {
            config,
            tools,
            budget,
            policy,
            depth,
            events,
            cache: None,
            model_id: None,
            background_jobs: None,
            workspace_remap: None,
            approval_classifier: None,
            decisions: None,
        }
    }

    /// Sets the registry model id of the adapter the loop runs on; passed to
    /// tools so delegation can fall back to the parent adapter.
    #[must_use]
    pub fn with_model_id(mut self, model_id: Option<String>) -> Self {
        self.model_id = model_id;
        self
    }

    /// Enables a turn-scoped read-only result cache; write successes
    /// invalidate overlapping path-scoped entries.
    #[must_use]
    pub fn with_cache(mut self, cache: Arc<Mutex<ToolResultCache>>) -> Self {
        self.cache = Some(cache);
        self
    }

    /// Registers created terminals as background jobs and clears a job when
    /// the model waits on it in the foreground.
    #[must_use]
    pub fn with_background_jobs(
        mut self,
        jobs: Option<crate::background_jobs::SharedBackgroundJobs>,
    ) -> Self {
        self.background_jobs = jobs;
        self
    }

    /// Remaps primary-checkout paths into an isolated worktree before policy
    /// evaluation and execution.
    #[must_use]
    pub fn with_workspace_remap(
        mut self,
        remap: Option<Arc<crate::workspace_isolation::WorkspacePathRemap>>,
    ) -> Self {
        self.workspace_remap = remap;
        self
    }

    /// Enables the opt-in risk classifier before host approval dispatch.
    #[must_use]
    pub fn with_approval_classifier(
        mut self,
        classifier: Option<Arc<crate::approval_classifier::ApprovalClassifier>>,
    ) -> Self {
        self.approval_classifier = classifier;
        self
    }

    /// Shares the runtime decision log for classifier audit entries.
    #[must_use]
    pub fn with_decisions(mut self, decisions: Option<Arc<Mutex<DecisionLog>>>) -> Self {
        self.decisions = decisions;
        self
    }

    /// Executes one tool intent, emitting the pending → in-progress →
    /// completed/failed update lifecycle.
    pub async fn execute(
        &self,
        intent: &ToolIntent,
        sink: &UpdateSink,
        client: &ClientBridge,
        cancel: watch::Receiver<bool>,
        task: &TaskNode,
        transcript: &[ModelMessage],
    ) -> Result<ToolResult, OrchestratorError> {
        // Isolated children see primary-checkout paths in prompts and scope
        // rules but must operate on their worktree; remap before validation,
        // policy, cache keys, and execution so every layer agrees.
        let mut remapped;
        let intent = match &self.workspace_remap {
            Some(remap) => {
                remapped = intent.clone();
                remap.remap_arguments(&mut remapped.arguments);
                &remapped
            }
            None => intent,
        };
        let tool = self.tools.lock().expect("tool registry poisoned").get(&intent.name);
        let Some(tool) = tool else {
            let result = ToolResult::failure(
                ToolErrorKind::Backend,
                format!("unknown tool: {}", intent.name),
            );
            emit_failed_tool(sink, intent, &result)?;
            return Ok(result);
        };
        let definition = tool.definition();

        if let Some(reason) = &intent.argument_error {
            // The model's own malformed JSON is a replayable tool error: return
            // the parse failure so it can correct the call on the next step.
            let result = ToolResult::failure(ToolErrorKind::InvalidArguments, reason.clone());
            emit_failed_tool(sink, intent, &result)?;
            return Ok(result);
        }

        if let Err(reason) = definition.validate_arguments(&intent.arguments) {
            let result = ToolResult::failure(ToolErrorKind::InvalidArguments, reason);
            emit_failed_tool(sink, intent, &result)?;
            return Ok(result);
        }

        let decision = self.policy.check_with_arguments(
            &definition,
            PolicyContext { subagent_depth: self.depth, active_delegates: 0 },
            &intent.arguments,
        );
        if !decision.allow {
            let reason = decision.reason.unwrap_or_else(|| "tool denied by policy".to_string());
            let result = ToolResult::failure(ToolErrorKind::PermissionDenied, reason);
            emit_failed_tool(sink, intent, &result)?;
            return Ok(result);
        }
        let mut auto_approved = false;
        if definition.host_approval || definition.classifier_eligible {
            if let Some(classifier) = &self.approval_classifier {
                let candidate = crate::approval_classifier::ApprovalCandidate::new(
                    &definition.name,
                    definition.side_effect_class,
                    definition.side_effect_subclass,
                    &intent.arguments,
                );
                let outcome = classifier.classify(&candidate).await;
                match &self.decisions {
                    Some(decisions) => classifier.record(
                        &candidate,
                        &outcome,
                        &mut decisions.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
                        &self.events,
                    ),
                    None => {
                        let mut decisions = DecisionLog::default();
                        classifier.record(&candidate, &outcome, &mut decisions, &self.events);
                    }
                }
                match &outcome {
                    crate::approval_classifier::ApprovalClassification::Deny { reason } => {
                        let result =
                            ToolResult::failure(ToolErrorKind::PermissionDenied, reason.clone());
                        emit_failed_tool(sink, intent, &result)?;
                        return Ok(result);
                    }
                    // A non-low classification keeps the interactive host prompt,
                    // so the approval waterfall stage must still observe it.
                    crate::approval_classifier::ApprovalClassification::NeedsApproval {
                        ..
                    } => {
                        self.events.record(OrchestratorEvent::ApprovalRequested {
                            tool_call_id: intent.tool_call_id.clone(),
                            tool_name: definition.name.clone(),
                        });
                    }
                    crate::approval_classifier::ApprovalClassification::AutoApprove { .. } => {
                        auto_approved = true;
                    }
                }
            } else {
                self.events.record(OrchestratorEvent::ApprovalRequested {
                    tool_call_id: intent.tool_call_id.clone(),
                    tool_name: definition.name.clone(),
                });
            }
        }
        {
            let mut budget = self.budget.lock().expect("budget tracker poisoned");
            budget.try_reserve_tool_call()?;
            budget.emit(&self.events);
        }

        // Read-only result cache: on a hit the tool is not executed, but the
        // update lifecycle is still streamed from the cached result and the
        // tool call still counts against the per-turn budget.
        let session_id = sink.session_id().to_string();
        // Plugin tool gates run after mandatory policy, budget reservation, and
        // the write-transaction/ownership checks above. A plugin may deny an
        // otherwise allowed call; it can never allow a mandatory denial.
        if let Some(gate) = self.policy.plugin_gate() {
            let decision = gate.check_tool(
                &definition,
                PolicyContext { subagent_depth: self.depth, active_delegates: 0 },
                &intent.arguments,
            );
            if !decision.allow {
                let reason =
                    decision.reason.unwrap_or_else(|| "tool denied by plugin gate".to_string());
                let result = ToolResult::failure(ToolErrorKind::PermissionDenied, reason);
                emit_failed_tool(sink, intent, &result)?;
                return Ok(result);
            }
        }
        if definition.is_cacheable_read()
            && let Some(cache) = &self.cache
        {
            let key = cache_key(
                &definition.name,
                &intent.arguments,
                &session_id,
                path_argument(&intent.arguments),
            );
            if let Some(cached) = cache.lock().expect("tool cache poisoned").get(&key) {
                sink.tool_call_pending(
                    &intent.tool_call_id,
                    &definition.name,
                    tool_kind(&definition),
                )
                .map_err(map_update_error)?;
                sink.tool_call_in_progress(&intent.tool_call_id, &definition.name, Vec::new())
                    .map_err(map_update_error)?;
                emit_tool_outcome(sink, intent, &cached)?;
                return Ok(cached);
            }
        }

        sink.tool_call_pending(&intent.tool_call_id, &definition.name, tool_kind(&definition))
            .map_err(map_update_error)?;
        sink.tool_call_in_progress(&intent.tool_call_id, &definition.name, Vec::new())
            .map_err(map_update_error)?;

        let arguments = intent.arguments.clone();
        let terminal_wait = TerminalWaitLimits {
            default: self.config.tool_timeouts.terminal_default,
            max: self.config.tool_timeouts.terminal_max,
        };
        let context = ToolCallContext {
            task: task.clone(),
            transcript: transcript.to_vec(),
            events: self.events.clone(),
            scope: self.policy.policy().scope.clone(),
            model_id: self.model_id.clone(),
            terminal_wait,
            auto_approved,
            tool_cache: self.cache.clone(),
        };
        let requested_ms = intent.arguments.get("timeout_ms").and_then(serde_json::Value::as_u64);
        let tool_timeout = self.config.tool_timeouts.effective_timeout(
            &definition.name,
            definition.side_effect_class,
            requested_ms,
        );
        let result = tokio::time::timeout(
            tool_timeout,
            tool.execute(arguments, client.clone(), cancel.clone(), context),
        )
        .await
        .unwrap_or_else(|_| {
            ToolResult::failure(
                ToolErrorKind::Timeout,
                format!("tool {} timed out after {tool_timeout:?}", definition.name),
            )
        });

        if *cancel.borrow() {
            return Err(OrchestratorError::Cancellation);
        }
        self.track_background_job(&definition, intent, &result);
        if let Some(cache) = &self.cache {
            let mut cache = cache.lock().expect("tool cache poisoned");
            if result.success {
                match definition.side_effect_class {
                    SideEffectClass::Read if definition.is_cacheable_read() => {
                        let key = cache_key(
                            &definition.name,
                            &intent.arguments,
                            &session_id,
                            path_argument(&intent.arguments),
                        );
                        cache.insert(key, result.clone());
                    }
                    SideEffectClass::Write => {
                        let paths = affected_paths(&definition, &intent.arguments);
                        if paths.is_empty() {
                            // Mutating tools with no declared path scope (for
                            // example external MCP writes) may touch any cached
                            // read, so fail closed by clearing the turn cache.
                            cache.clear();
                        } else {
                            for path in paths {
                                cache.invalidate_path(&session_id, &path);
                            }
                        }
                    }
                    SideEffectClass::Execute => cache.clear(),
                    _ => {}
                }
            }
        }
        emit_tool_outcome(sink, intent, &result)?;
        Ok(result)
    }

    /// Records or clears background terminal jobs from terminal lifecycle
    /// outcomes. Only successful calls change registry state.
    pub(crate) fn track_background_job(
        &self,
        definition: &ToolDefinition,
        intent: &ToolIntent,
        result: &ToolResult,
    ) {
        let Some(jobs) = &self.background_jobs else {
            return;
        };
        if !result.success {
            return;
        }
        match definition.name.as_str() {
            "create_terminal" | "ee_terminal_create" => {
                let background = definition.name != "create_terminal"
                    || intent
                        .arguments
                        .get("background")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(true);
                if !background {
                    return;
                }
                let Some(terminal_id) = result_terminal_id(result) else {
                    return;
                };
                let command = command_description(&intent.arguments)
                    .unwrap_or_else(|| String::from("terminal command"));
                if definition.name == "ee_terminal_create" {
                    jobs.register_mcp_terminal(terminal_id, command);
                } else {
                    jobs.register(terminal_id, command);
                }
            }
            "ee_terminal_open" => {
                let Some(terminal_id) = result_terminal_id(result) else {
                    return;
                };
                let command = command_description(&intent.arguments).unwrap_or_else(|| {
                    intent
                        .arguments
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .filter(|name| !name.trim().is_empty())
                        .map_or_else(|| String::from("interactive shell"), str::to_owned)
                });
                jobs.register_mcp_session(terminal_id, command);
            }
            "ee_terminal_list" => register_listed_terminals(jobs, result),
            "wait_for_terminal_exit" | "ee_terminal_wait" | "ee_terminal_wait_long" => {
                if let Some(terminal_id) =
                    intent.arguments.get("terminal_id").and_then(serde_json::Value::as_str)
                {
                    jobs.note_foreground_wait(terminal_id);
                }
            }
            "ee_terminal_wait_activity" => {
                if wait_activity_saw_exit(result)
                    && let Some(terminal_id) =
                        intent.arguments.get("terminal_id").and_then(serde_json::Value::as_str)
                {
                    jobs.note_foreground_wait(terminal_id);
                }
            }
            "kill_terminal" | "release_terminal" | "ee_terminal_kill" | "ee_terminal_release" => {
                if let Some(terminal_id) =
                    intent.arguments.get("terminal_id").and_then(serde_json::Value::as_str)
                {
                    jobs.note_terminal_closed(terminal_id);
                }
            }
            _ => {}
        }
    }
}

fn result_terminal_id(result: &ToolResult) -> Option<String> {
    if let Some(id) = result
        .structured_output
        .as_ref()
        .and_then(|value| value.get("terminal_id").or_else(|| value.get("terminalId")))
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.trim().is_empty())
    {
        return Some(id.to_owned());
    }
    let trimmed = result.text_output.trim();
    (!trimmed.is_empty() && !trimmed.chars().any(char::is_whitespace)).then(|| trimmed.to_owned())
}

fn command_description(arguments: &serde_json::Value) -> Option<String> {
    let command = arguments
        .get("command")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|command| !command.is_empty())?;
    let args = arguments
        .get("args")
        .and_then(serde_json::Value::as_array)
        .map(|args| args.iter().filter_map(serde_json::Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    let mut description = command.to_owned();
    for arg in args {
        description.push(' ');
        description.push_str(arg);
    }
    Some(description)
}

fn register_listed_terminals(
    jobs: &crate::background_jobs::BackgroundJobRegistry,
    result: &ToolResult,
) {
    let Some(terminals) = result
        .structured_output
        .as_ref()
        .and_then(|value| value.get("terminals"))
        .and_then(serde_json::Value::as_array)
    else {
        return;
    };
    for terminal in terminals {
        if terminal.get("running").and_then(serde_json::Value::as_bool) != Some(true) {
            continue;
        }
        let Some(id) = terminal
            .get("terminal_id")
            .or_else(|| terminal.get("terminalId"))
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.trim().is_empty())
        else {
            continue;
        };
        let kind = terminal.get("kind").and_then(serde_json::Value::as_str).unwrap_or("command");
        let command = terminal
            .get("command")
            .and_then(serde_json::Value::as_str)
            .filter(|command| !command.trim().is_empty())
            .unwrap_or("terminal command");
        let args = terminal
            .get("args")
            .and_then(serde_json::Value::as_array)
            .map(|args| args.iter().filter_map(serde_json::Value::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        let mut description = command.to_owned();
        for arg in args {
            description.push(' ');
            description.push_str(arg);
        }
        if description.trim() == "terminal command"
            && let Some(name) = terminal
                .get("name")
                .and_then(serde_json::Value::as_str)
                .filter(|name| !name.trim().is_empty())
        {
            description = name.to_owned();
        }
        if kind == "pty" {
            jobs.register_mcp_session(id, description);
        } else {
            jobs.register_mcp_terminal(id, description);
        }
    }
}

fn wait_activity_saw_exit(result: &ToolResult) -> bool {
    result.structured_output.as_ref().is_some_and(|value| {
        value.get("activity").and_then(serde_json::Value::as_str) == Some("exit")
            || value.get("running").and_then(serde_json::Value::as_bool) == Some(false)
    })
}

/// Maps an SDK-side-effect class onto the ACP `ToolKind` update vocabulary.
fn tool_kind(definition: &ToolDefinition) -> ToolKind {
    match definition.side_effect_class {
        SideEffectClass::Read => ToolKind::Read,
        SideEffectClass::Write => ToolKind::Edit,
        SideEffectClass::Execute => ToolKind::Execute,
        SideEffectClass::Delegate => ToolKind::Other,
    }
}

/// Emits the completed/failed tool-call update for a finished tool.
pub(crate) fn emit_tool_outcome(
    sink: &UpdateSink,
    intent: &ToolIntent,
    result: &ToolResult,
) -> Result<(), OrchestratorError> {
    if result.success {
        let content = vec![ToolCallContent::from(ContentBlock::Text(TextContent::new(
            result.summary_text(),
        )))];
        sink.tool_call_completed(&intent.tool_call_id, &intent.name, content)
            .map_err(map_update_error)
    } else {
        emit_failed_tool(sink, intent, result)
    }
}

/// Emits a failed tool-call update carrying the error summary as content.
fn emit_failed_tool(
    sink: &UpdateSink,
    intent: &ToolIntent,
    result: &ToolResult,
) -> Result<(), OrchestratorError> {
    sink.tool_call_failed(&intent.tool_call_id, &intent.name, result.summary_text())
        .map_err(map_update_error)
}

fn map_update_error(error: UpdateSinkError) -> OrchestratorError {
    OrchestratorError::InvalidState(format!("update emission failed: {error}"))
}
