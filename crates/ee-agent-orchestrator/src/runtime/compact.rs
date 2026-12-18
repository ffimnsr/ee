//! `impl OrchestratorRuntime` methods: compact.
use super::*;

use ee_agent_acp_server::ProviderError;

use crate::compaction::CompactionStageCounts;
use crate::memory_compaction::CompactionReport;
use crate::model::{CompactionCheckpoint, ModelError};
use crate::usage::ModelUsage;

/// Everything one compaction turn commits after its summary succeeds.
struct CompactionCommit<'a> {
    ctx: &'a PromptContext,
    sink: &'a UpdateSink,
    original_memory: MemoryStore,
    staged_memory: MemoryStore,
    deterministic: CompactionReport,
    counts: CompactionStageCounts,
    summary: &'a str,
    retained_context_bytes: usize,
    usage: ModelUsage,
}

impl OrchestratorRuntime {
    /// Runs one strategic turn: selects a `TurnStrategy` from observed
    /// context, records the decision as an event, executes the strategy
    /// wrapper, and returns the ACP result together with the typed
    /// `FinalResponse`.  Strategy execution never bypasses the configured
    /// budget, policy, or cancellation gates.
    pub async fn run_turn_strategic(
        &self,
        ctx: PromptContext,
        input: StrategicInput,
        sink: UpdateSink,
        client: ClientBridge,
        cancel: watch::Receiver<bool>,
    ) -> Result<TurnResult, OrchestratorError> {
        self.run_turn_strategic_recording(ctx, input, sink, client, cancel, EventRecorder::new())
            .await
    }
    /// Same as [`OrchestratorRuntime::run_turn_strategic`] but records every
    /// loop decision (including `StrategySelected`) into `events`.
    pub(crate) async fn run_turn_strategic_recording(
        &self,
        ctx: PromptContext,
        input: StrategicInput,
        sink: UpdateSink,
        client: ClientBridge,
        cancel: watch::Receiver<bool>,
        events: EventRecorder,
    ) -> Result<TurnResult, OrchestratorError> {
        self.subagents.synthesis().reset();
        let (title, description) = task_summary(&ctx);
        let (task, task_graph) = {
            let mut tasks = self.tasks.lock().expect("task graph poisoned");
            let task = tasks.create_root(&title, &description);
            let graph = tasks.clone();
            (task, graph)
        };
        // Plan emission precedes any tool work: the client sees the active
        // plan before the first execution.
        sink.plan_replace(self.plan_entries_for_emission()).map_err(|error| {
            OrchestratorError::InvalidState(format!("plan emission failed: {error}"))
        })?;
        // Fresh slice: strategic turns re-anchor the deadline too.
        self.budget
            .lock()
            .expect("budget tracker poisoned")
            .reset_deadline(self.config.turn_timeout);
        let prompt_text = ctx
            .prompt
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.text.clone()),
                ContentBlock::Resource(resource) => match &resource.resource {
                    ee_agent_protocol::EmbeddedResourceResource::TextResourceContents(text) => {
                        Some(text.text.clone())
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ");
        let context_plan: Option<ContextPlan> = input
            .context
            .as_ref()
            .map(|context| ContextPlanner.plan(context, &ContextPlannerConfig::default()));
        // Transaction evidence is host-observed and immutable within this
        // strategic turn. Keep it separate from model/tool prose, then use it
        // to prevent unsupported verified completion claims below.
        let write_transaction = input.write_transaction.clone();
        let strategy_ctx = StrategyContext {
            prompt_text,
            has_code_changes: input.has_code_changes,
            validation_tools_available: input.validation_tools_available,
            delegation_allowed: self.policy().policy().allow_delegate,
            task_graph: task_graph.clone(),
            tool_definitions: crate::tools::canonical_tool_definitions_for_protocol(
                self.tools.lock().expect("tool registry poisoned").definitions(),
                None,
                client.is_v2(),
            ),
        };
        let decision = StrategySelector.select(&strategy_ctx);
        events.record(OrchestratorEvent::StrategySelected {
            strategy: decision.strategy,
            reason: decision.reason,
        });
        let memory = self.memory.lock().expect("memory store poisoned").compact_context();
        let execution_log: Arc<Mutex<Vec<ToolExecutionLogEntry>>> =
            Arc::new(Mutex::new(Vec::new()));
        let run = StrategyRun {
            task: task.clone(),
            task_graph,
            sink,
            client,
            cancel,
            execution_log: execution_log.clone(),
        };
        let mut validation = ValidationRecorder::new();
        let model = self.model_for_turn()?;
        let policy = self.policy();
        let executor = StrategyExecutor::new(
            self.config.clone(),
            model,
            self.tools.clone(),
            self.budget.clone(),
            policy,
            self.tasks.clone(),
            events.clone(),
        )
        .with_plan(self.todo_plan.clone())
        .with_read_only_tools(self.read_only_tools())
        .with_session_context(self.session_context_snapshot())
        .with_reasoning_effort(self.selected_reasoning_effort())
        .with_subagent_synthesis(self.subagents.synthesis())
        .with_background_jobs(self.background_jobs.clone());
        let (prompt_result, reflection) = executor
            .execute(decision.strategy, ctx, memory, context_plan.as_ref(), run, &mut validation)
            .await?;
        let log = execution_log.lock().expect("execution log poisoned").clone();
        let changed_files = changed_files_from_log(&log, &task.id);
        let progress = ProgressTracker::from_execution_log(
            &log,
            &validation,
            (reflection.review_calls > 0).then_some(reflection.findings.len()),
        )
        .score(&self.tasks.lock().expect("task graph poisoned").clone());
        let capabilities = {
            let definitions = self.tools.lock().expect("tool registry poisoned").definitions();
            crate::stop_gate::evidence_capabilities_for(&definitions)
        };
        let derived_evidence = input.completion_evidence.is_none().then(|| {
            crate::stop_gate::completion_evidence_from_log_with_requirements(
                &log,
                &changed_files,
                capabilities.requirements(),
            )
        });
        let completion_evidence = input.completion_evidence.as_ref().or(derived_evidence.as_ref());
        let mut effective_validation = validation.clone();
        if effective_validation.records().is_empty() {
            for record in crate::stop_gate::validation_records_from_log(&log) {
                effective_validation.record_evidence(record);
            }
        }
        let mut final_response = FinalResponseBuilder {
            changed_files,
            validation: &effective_validation,
            // Host evidence wins; loop evidence is the fallback when the ACP
            // host did not supply current-turn completion facts.
            completion_evidence,
            unresolved_risks: Vec::new(),
            follow_up_suggestions: Vec::new(),
            task_graph: &self.tasks.lock().expect("task graph poisoned").clone(),
            memory: &self.memory.lock().expect("memory store poisoned").clone(),
            progress: Some(&progress),
        }
        .build();
        if let Some(transaction) = &write_transaction {
            transaction.constrain_completion(&mut final_response.completion);
            final_response.can_finish = final_response.completion.is_verified();
        }
        Ok(TurnResult {
            context_plan,
            prompt_result,
            strategy: decision,
            final_response,
            write_transaction,
            reflection,
        })
    }
    /// Runs one `/compact` turn without provider-owned conversation history.
    pub async fn run_compact_turn(
        &self,
        ctx: PromptContext,
        sink: UpdateSink,
        cancel: watch::Receiver<bool>,
        instructions: Option<String>,
        prompt: Option<PromptBundle>,
    ) -> Result<PromptResult, OrchestratorError> {
        self.run_compact_turn_with_history(ctx, sink, cancel, instructions, prompt, Vec::new())
            .await
    }
    /// Runs one `/compact` turn with bounded provider-owned conversation
    /// history included in compaction context. Memory changes commit only
    /// after model response, usage validation, summary validation, and staged
    /// summary insertion all succeed.
    pub async fn run_compact_turn_with_history(
        &self,
        ctx: PromptContext,
        sink: UpdateSink,
        cancel: watch::Receiver<bool>,
        instructions: Option<String>,
        prompt: Option<PromptBundle>,
        recent_messages: Vec<ModelMessage>,
    ) -> Result<PromptResult, OrchestratorError> {
        self.run_compact_turn_recording(
            ctx,
            sink,
            cancel,
            instructions,
            prompt,
            recent_messages,
            self.events.clone(),
            false,
        )
        .await
    }
    /// Runs compaction from inside a model tool call. `nested` keeps the
    /// durable session log on the enclosing turn instead of starting a new one.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_compact_turn_recording(
        &self,
        ctx: PromptContext,
        sink: UpdateSink,
        cancel: watch::Receiver<bool>,
        instructions: Option<String>,
        prompt: Option<PromptBundle>,
        recent_messages: Vec<ModelMessage>,
        events: EventRecorder,
        nested: bool,
    ) -> Result<PromptResult, OrchestratorError> {
        if *cancel.borrow() {
            return Err(OrchestratorError::Cancellation);
        }
        // Normalize once here so both consumers (the strategy plan's evidence and
        // the provider-native compactor body) see a repaired transcript. The
        // pipeline normalizes again as stage 0, which is idempotent.
        let recent_messages = crate::transcript_normalize::normalize_transcript(&recent_messages);
        // Compaction changes the session summary; the next turn must resend a
        // full runtime snapshot rather than a delta against pre-compaction state.
        // Nested compaction runs before the enclosing turn commits its runtime
        // plane, so there is no retained delta to clear.
        if !nested {
            self.clear_runtime_plane(&ctx.session_id.to_string());
        }
        // Stage every memory mutation. Failed compaction leaves live memory
        // byte-for-byte unchanged.
        let original_memory = self.memory.lock().expect("memory store poisoned").clone();
        let tasks = self.tasks.lock().expect("task graph poisoned").clone();
        let budget_snapshot = self.budget.lock().expect("budget tracker poisoned").snapshot();
        let recent_events = events.events();
        let strategy = self.config.compaction.select()?;
        let max_input_bytes = crate::compaction::effective_compact_max_input_bytes(
            self.config.compaction.max_input_bytes,
            self.active_context_window_tokens(),
        );
        let plan = strategy.plan(&crate::compaction::CompactionInput {
            tasks: &tasks,
            memory: &original_memory,
            memory_config: &self.config.compaction.memory,
            recent_messages: &recent_messages,
            recent_events: &recent_events,
            budget: &budget_snapshot,
            max_input_bytes,
            instructions: instructions.as_deref(),
            keep_recent_multimodal_turns: self.config.compaction.keep_recent_multimodal_turns,
        });
        let deterministic = plan.deterministic;
        let counts = plan.counts;
        let context = plan.context;
        let staged_memory = plan.staged_memory;
        // 3. One model call, no tools, bounded by the per-turn timeout and
        //    observing cancellation before and after.
        let mut system = plan.prompt;
        if !context.is_empty() {
            system.push_str("\n\n## Session evidence\n");
            system.push_str(&context);
        }
        if let Some(prompt) = prompt {
            if !prompt.stable.trim().is_empty() {
                system.push_str("\n\n");
                system.push_str(&prompt.stable);
            }
            if let Some(runtime) =
                prompt.runtime.filter(|snapshot| !snapshot.text.trim().is_empty())
            {
                system.push_str("\n\n");
                system.push_str(&runtime.text);
            }
        }
        let user_prompt =
            instructions.as_deref().filter(|text| !text.trim().is_empty()).map_or_else(
                || "Compress the session into a continuation summary.".to_string(),
                str::to_string,
            );
        let session_id = ctx.session_id.to_string();
        let active_model_id = self.selected_model().unwrap_or_else(|| DEFAULT_MODEL_ID.to_string());
        let mut session = self.session_context_snapshot();
        if session.session_id.is_empty() {
            session.session_id = session_id.clone();
        }
        // Provider-native compaction runs first when configured. `Auto` keeps the
        // local path as the fallback, so a route that lacks the capability still
        // compacts instead of failing the turn.
        if self.config.compaction.mode.uses_provider() {
            let mut messages = recent_messages.clone();
            if messages.is_empty() {
                messages = vec![
                    ModelMessage::text(ModelRole::System, system.clone()),
                    ModelMessage::text(ModelRole::User, user_prompt.clone()),
                ];
            }
            let task = TaskNode::new(
                TaskId::new("compact-session"),
                "compact session",
                "provider-native session compaction",
            );
            self.budget
                .lock()
                .expect("budget tracker poisoned")
                .reset_deadline(self.config.turn_timeout);
            {
                let mut budget = self.budget.lock().expect("budget tracker poisoned");
                budget.try_reserve_model_call()?;
                budget.emit(&events);
            }
            events.record(OrchestratorEvent::ModelRequested { iteration: 1 });
            let request = ModelRequest::new(messages, Vec::new(), budget_snapshot, task)
                .with_model_id(Some(active_model_id.clone()))
                .with_session(Some(session.clone()));
            let model = self.model_for_turn()?;
            let call = model.compact(request, cancel.clone());
            let compacted = match if let Some(limit) = self.config.turn_timeout {
                tokio::time::timeout(limit, call).await
            } else {
                Ok(call.await)
            } {
                Ok(result) => result,
                Err(_) => {
                    return Err(OrchestratorError::Timeout(
                        "provider compaction exceeded the turn timeout".into(),
                    ));
                }
            };
            match compacted {
                Ok(outcome) => {
                    events.record(OrchestratorEvent::ModelResponded { iteration: 1 });
                    {
                        let mut budget = self.budget.lock().expect("budget tracker poisoned");
                        budget.record_model_usage(
                            outcome.summary_text().len(),
                            outcome.usage.input_tokens,
                            outcome.usage.output_tokens,
                        )?;
                        budget.emit(&events);
                    }
                    if *cancel.borrow() {
                        return Err(OrchestratorError::Cancellation);
                    }
                    if let Some(checkpoint) = outcome.checkpoint.clone() {
                        self.remember_compaction_checkpoint(&session_id, checkpoint);
                    }
                    let summary = outcome.summary_text();
                    if summary.trim().is_empty() {
                        return Err(OrchestratorError::InvalidState(
                            "provider compaction returned no summary text; memory unchanged".into(),
                        ));
                    }
                    return self.commit_compaction_summary(CompactionCommit {
                        ctx: &ctx,
                        sink: &sink,
                        original_memory,
                        staged_memory,
                        deterministic,
                        counts,
                        summary: summary.trim(),
                        retained_context_bytes: context.len(),
                        usage: outcome.usage,
                    });
                }
                Err(ModelError::UnsupportedCompaction(detail))
                    if self.config.compaction.mode == crate::compaction::CompactionMode::Auto =>
                {
                    events.record(OrchestratorEvent::Error {
                        error: format!(
                            "provider compaction unavailable; using local summary: {detail}"
                        ),
                    });
                }
                Err(ModelError::Provider(ProviderError::UnsupportedCompaction(detail)))
                    if self.config.compaction.mode == crate::compaction::CompactionMode::Auto =>
                {
                    events.record(OrchestratorEvent::Error {
                        error: format!(
                            "provider compaction endpoint is unavailable; using local summary: {detail}"
                        ),
                    });
                }
                Err(error) => return Err(error.into()),
            }
        }
        let mut system_message = ModelMessage::text(ModelRole::System, system);
        system_message.metadata.insert(String::from("ee_prompt"), String::from("compaction"));
        let mut user_message = ModelMessage::text(ModelRole::User, user_prompt);
        user_message.metadata.insert(String::from("ee_prompt"), String::from("compaction"));
        let transcript = vec![system_message, user_message];
        // Fail closed before the compaction model call: the durable log must
        // hold the effective request.
        if let Some(store) = &self.session_logs {
            let log = store.log_for(&session_id);
            // A tool-initiated compaction is an auxiliary model call inside
            // the enclosing turn; starting a new turn here would split the
            // loop's log records. Only standalone `/compact` turns begin one.
            if !nested {
                log.begin_turn();
                log.set_iteration(1);
                log.record_request(
                    &transcript,
                    &[],
                    crate::session_log::projection_hash(&transcript),
                    &budget_snapshot,
                    Some(&active_model_id),
                )?;
            }
        }
        let task = TaskNode::new(
            TaskId::new("compact-session"),
            "compact session",
            "LLM session compaction summary",
        );
        let model = self.model_for_turn()?;
        // Fresh slice: the compaction model call gets the full per-turn
        // timeout, regardless of how long the session idled.
        self.budget
            .lock()
            .expect("budget tracker poisoned")
            .reset_deadline(self.config.turn_timeout);
        // The compaction model call consumes budget like any other call;
        // budget exhaustion or token caps fail closed.
        {
            let mut budget = self.budget.lock().expect("budget tracker poisoned");
            budget.try_reserve_model_call()?;
            budget.emit(&events);
        }
        events.record(OrchestratorEvent::ModelRequested { iteration: 1 });
        let request = ModelRequest::new(transcript, Vec::new(), budget_snapshot, task)
            .with_model_id(Some(active_model_id))
            .with_session(Some(session));
        // Use the streaming transport path (identical to normal turns) so
        // providers that require `stream: true` and session affinity headers
        // (such as OpenCode Go) accept compaction calls cleanly.
        let call = crate::streaming::run_streaming_response(
            |stream_sink| model.complete_streaming(request, cancel.clone(), stream_sink),
            None,
            &cancel,
            "compact-stream",
        );
        let response = match if let Some(limit) = self.config.turn_timeout {
            tokio::time::timeout(limit, call).await
        } else {
            Ok(call.await)
        } {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => return Err(error),
            Err(_) => {
                return Err(OrchestratorError::Timeout(
                    "compaction model call exceeded the turn timeout".into(),
                ));
            }
        };
        events.record(OrchestratorEvent::ModelResponded { iteration: 1 });
        {
            let mut budget = self.budget.lock().expect("budget tracker poisoned");
            budget.record_model_usage(
                response.text.len(),
                response.usage.input_tokens,
                response.usage.output_tokens,
            )?;
            budget.emit(&events);
        }
        if *cancel.borrow() {
            return Err(OrchestratorError::Cancellation);
        }
        let summary = response.text.trim();
        if summary.is_empty() {
            return Err(OrchestratorError::InvalidState(
                "compaction summary was empty; memory unchanged".into(),
            ));
        }
        self.commit_compaction_summary(CompactionCommit {
            ctx: &ctx,
            sink: &sink,
            original_memory,
            staged_memory,
            deterministic,
            counts,
            summary,
            retained_context_bytes: context.len(),
            usage: response.usage,
        })
    }

    /// Stores the redacted continuation summary and emits the bounded report.
    ///
    /// Shared by the local and provider-native paths so memory commit, the
    /// durable log, and the ACP report stay identical regardless of where the
    /// summary came from.
    fn commit_compaction_summary(
        &self,
        commit: CompactionCommit<'_>,
    ) -> Result<PromptResult, OrchestratorError> {
        let CompactionCommit {
            ctx,
            sink,
            original_memory,
            staged_memory,
            deterministic,
            counts,
            summary,
            retained_context_bytes,
            usage,
        } = commit;
        // 4. Store the redacted summary as model-derived session memory;
        //    insertion is additive and never touches protected keys.
        let mut staged_memory = staged_memory;
        let guard = SensitiveDataGuard::new();
        let redacted_summary = guard.redact(summary);
        let item = MemoryItem::new(SESSION_SUMMARY_KEY, redacted_summary.clone());
        let summary_bytes = item.byte_size();
        staged_memory.insert(item).map_err(|error| {
            OrchestratorError::InvalidState(format!("failed to store compaction summary: {error}"))
        })?;
        {
            let mut memory = self.memory.lock().expect("memory store poisoned");
            if *memory != original_memory {
                return Err(OrchestratorError::InvalidState(
                    "memory changed during compaction; retry to avoid overwriting newer facts"
                        .into(),
                ));
            }
            *memory = staged_memory;
        }
        let session_id = ctx.session_id.to_string();
        if let Some(store) = &self.session_logs {
            let log = store.log_for(&session_id);
            let _ = log.record_compaction(
                counts.pruned_tool_results,
                counts.deduped_messages,
                counts.dropped_messages,
            );
            // Persist the redacted summary under a tagged message right after
            // the compaction marker so a durable reload restores
            // `summary:session` without replaying pre-compaction turns.
            let mut summary_message =
                ModelMessage::text(ModelRole::Assistant, redacted_summary.clone());
            summary_message
                .metadata
                .insert(String::from("ee_prompt"), String::from("compaction_summary"));
            summary_message
                .metadata
                .insert(String::from("ee_compaction_summary"), String::from("true"));
            let _ = log.record_message(&summary_message, None);
        }
        let report = CompactTurnReport {
            merged_duplicates: deterministic.merged_duplicates,
            decayed_observations: deterministic.decayed_observations,
            preserved_protected: deterministic.preserved_protected,
            summary_bytes,
            retained_context_bytes,
            pruned_tool_results: counts.pruned_tool_results,
            deduped_messages: counts.deduped_messages,
            offloaded_multimodal: counts.offloaded_multimodal,
            dropped_messages: counts.dropped_messages,
        };
        let report_text = format!("{}\n\n{redacted_summary}", report.to_status_text());
        let _ = sink.agent_message_chunk("compact-report", report_text);
        Ok(prompt_result_with_usage(ee_agent_protocol::StopReason::EndTurn, usage))
    }

    /// Restores a previously persisted compaction summary into session memory
    /// during durable `session/load`.
    pub(crate) fn restore_session_summary(&self, summary: String) {
        let mut memory = self.memory.lock().expect("memory store poisoned");
        let _ = memory.insert(MemoryItem::new(SESSION_SUMMARY_KEY, summary));
    }

    /// Retains one opaque provider checkpoint for later replay in this session.
    fn remember_compaction_checkpoint(&self, session_id: &str, checkpoint: CompactionCheckpoint) {
        self.compaction_checkpoints
            .lock()
            .expect("compaction checkpoint map poisoned")
            .insert(session_id.to_string(), checkpoint);
    }
}
