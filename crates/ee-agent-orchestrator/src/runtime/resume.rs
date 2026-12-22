//! `impl OrchestratorRuntime` methods: resume.
use super::*;

impl OrchestratorRuntime {
    /// Resumes an interrupted turn from its latest checkpoint: restores the
    /// stores (fresh deadline slice, cumulative counters retained), appends
    /// the new prompt to the checkpoint transcript tail, and runs the loop
    /// with the completed-tool idempotency guard.  `provider` must match the
    /// checkpoint's provider identity (crash-restore validation).
    pub async fn resume_turn(
        &self,
        ctx: PromptContext,
        sink: UpdateSink,
        client: ClientBridge,
        cancel: watch::Receiver<bool>,
        prompt: PromptBundle,
        provider: &str,
    ) -> Result<TurnOutcome, OrchestratorError> {
        self.resume_turn_with_metadata(RecoveryTurnRequest {
            inputs: TurnInputs { ctx, sink, client, cancel, prompt },
            provider,
            metadata: RecoveryTurnMetadata::default(),
        })
        .await
    }
    pub(super) async fn resume_turn_with_metadata(
        &self,
        request: RecoveryTurnRequest<'_>,
    ) -> Result<TurnOutcome, OrchestratorError> {
        let RecoveryTurnRequest { inputs, provider, metadata } = request;
        let TurnInputs { ctx, sink, client, cancel, prompt } = inputs;
        *self.last_turn_changed_files.lock().expect("last turn changed files poisoned") =
            Vec::new();
        *self.last_turn_validation.lock().expect("last turn validation poisoned") =
            ValidationRecorder::new();
        *self.last_turn_execution_log.lock().expect("last turn execution log poisoned") =
            Vec::new();
        *self.last_repair_stop.lock().expect("last repair stop poisoned") = None;
        let session_id = ctx.session_id.to_string();
        // Resume always starts from a full runtime snapshot: a checkpoint may
        // predate the retained delta base.
        self.clear_runtime_plane(&session_id);
        self.subagents.synthesis().reset();
        let Some((checkpoint_id, checkpoint)) =
            self.checkpoints.load_latest(&session_id).map_err(|error| {
                OrchestratorError::Serialization(format!(
                    "failed to load pending checkpoint: {error}"
                ))
            })?
        else {
            return Err(OrchestratorError::InvalidState(format!(
                "no pending checkpoint for session {session_id}"
            )));
        };
        if checkpoint.provider != provider {
            return Err(OrchestratorError::PolicyDenied(format!(
                "checkpoint provider {:?} does not match {:?}; refusing restore",
                checkpoint.provider, provider
            )));
        }
        let resume = checkpoint.resume.clone().ok_or_else(|| {
            OrchestratorError::InvalidState("checkpoint has no resumable turn state".into())
        })?;
        if let Some(in_flight) = &resume.in_flight {
            return Err(OrchestratorError::PolicyDenied(format!(
                "pending {} operation {} ({}) has ambiguous completion; explicitly abandon with /discard before another turn",
                in_flight.tool_name, in_flight.tool_call_id, in_flight.arguments_fingerprint
            )));
        }
        if resume.transcript.is_empty() && ctx.prompt.is_empty() {
            return Err(OrchestratorError::InvalidState(
                "durable recovery omits transcript content; send a fresh prompt or explicitly abandon with /discard"
                    .into(),
            ));
        }
        // Prefer the durable append-only log over the checkpoint's in-memory
        // tail: it is the complete model-visible history, bounded only at
        // projection time.
        let (history, history_ids) = match self.session_logs.as_ref() {
            Some(store) => {
                let replayed = store
                    .log_for(&session_id)
                    .replay_messages_bounded(self.config.memory_limit_bytes)?;
                if replayed.is_empty() {
                    (resume.transcript.clone(), Vec::new())
                } else {
                    let ids = replayed.iter().map(|(id, _)| Some(id.clone())).collect();
                    (replayed.into_iter().map(|(_, message)| message).collect(), ids)
                }
            }
            None => (resume.transcript.clone(), Vec::new()),
        };
        if session_timeout_expired(
            &self.config,
            resume.first_started_at_millis,
            current_unix_millis(),
        ) {
            self.checkpoints.delete_session(&session_id);
            return Err(OrchestratorError::InvalidState(
                "session exceeded its cumulative timeout; checkpoint discarded".into(),
            ));
        }
        self.restore_from_checkpoint(&checkpoint)?;
        let mut resumed = resume.clone();
        resumed.resumed_count += 1;
        self.events.record(OrchestratorEvent::TurnResumed {
            session_id: session_id.clone(),
            checkpoint_id: checkpoint_id.clone(),
            resumed_count: resumed.resumed_count,
        });
        let mut transcript = Transcript::new();
        let steer = ctx.steer.clone();
        let mut prompt_messages = Vec::new();
        // Only append `ctx.prompt` when it carries genuinely new user input.
        // Callers that re-send the original prompt on manual or auto resume
        // would otherwise duplicate the user message already in `history`.
        if !ctx.prompt.is_empty() {
            let incoming = Transcript::from_prompt(&ctx).messages;
            let last_user_content = history
                .iter()
                .rev()
                .find(|message| {
                    message.role == ModelRole::User
                        && !crate::prompt::context::is_rebuildable_prompt_plane(message)
                })
                .map(|existing| &existing.content);
            for message in incoming {
                let is_duplicate_user = message.role == ModelRole::User
                    && !crate::prompt::context::is_rebuildable_prompt_plane(&message)
                    && last_user_content.is_some_and(|existing| existing == &message.content);
                if !is_duplicate_user {
                    prompt_messages.push(message);
                }
            }
        }
        let memory = self.memory.lock().expect("memory store poisoned").compact_context();
        let repair_prompt = prompt.clone();
        let full_runtime = prompt.runtime.clone();
        TurnSystemContext {
            history,
            history_ids,
            memory,
            stable: (!prompt.stable.trim().is_empty()).then_some(prompt.stable),
            global: prompt.global,
            retained_runtime: None,
            runtime: prompt.runtime,
            workspace: prompt.workspace,
            prompt_instructions: prompt.prompt_instructions,
            mcp: prompt.mcp,
            task_context: None,
        }
        .apply_to_transcript(&mut transcript, prompt_messages);
        let handle = CheckpointHandle::new(self.checkpoints.clone(), &session_id, provider)
            .with_capture_metadata(metadata.checkpoint_context, metadata.evidence_refs);
        let model = self.model_for_turn()?;
        let policy = self.policy();
        let truncation_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // Seed the execution log with completed calls recorded before the
        // pause so StopGate and post-write validation still see prior writes.
        let seeded_log: Vec<ToolExecutionLogEntry> = resumed
            .completed_tools
            .iter()
            .map(|call| ToolExecutionLogEntry {
                tool_call_id: call.tool_call_id.clone(),
                tool_name: call.tool_name.clone(),
                side_effect_class: Some(call.side_effect_class),
                arguments: call.arguments.clone(),
                success: call.success,
                summary: call.summary.clone(),
                structured_output: None,
            })
            .collect();
        let execution_log = Arc::new(Mutex::new(seeded_log));
        let compaction_checkpoint = self
            .compaction_checkpoints
            .lock()
            .expect("compaction checkpoint map poisoned")
            .get(&session_id)
            .cloned();
        let compact_tool = self.build_compact_tool_hook(&ctx.session_id, &sink, &cancel);
        let engine = LoopEngine::new(
            self.config_for_turn(),
            model,
            self.tools.clone(),
            self.budget.clone(),
            policy,
            self.events.clone(),
            LoopOptions {
                graph: Some(self.tasks.clone()),
                plan: Some(self.todo_plan.clone()),
                session_title: Some(self.pending_title.clone()),
                read_only_tools: self.read_only_tools(),
                available_models: self.models.advertised(),
                model_id: Some(DEFAULT_MODEL_ID.to_string()),
                reasoning_effort: self.selected_reasoning_effort(),
                memory: Some(self.memory.clone()),
                checkpoint: Some(handle),
                resume_state: Some(resumed),
                truncation_flag: Some(truncation_flag.clone()),
                session_log: self.session_logs.as_ref().map(|store| store.log_for(&session_id)),
                plane_id_cache: self
                    .session_logs
                    .as_ref()
                    .map(|_| self.plane_id_cache(&session_id)),
                transcript_out: Some(self.last_turn_transcript.clone()),
                transcript_ids_out: Some(self.last_turn_transcript_ids.clone()),
                execution_log: Some(execution_log.clone()),
                stop_gate: self.config.stop_gate.enabled.then(|| self.config.stop_gate.bounded()),
                compact_tool,
                background_jobs: Some(self.background_jobs.clone()),
                decisions: Some(self.decisions.clone()),
                approval_classifier: self.approval_classifier(),
                until: self.until_hook(),
                compaction_checkpoint,
                subagent_synthesis: Some(self.subagents.synthesis()),
                workspace_instructions: self.workspace_instruction_tracker(),
                metrics: Some(self.metrics.clone()),
                session_context: Some(self.session_context_snapshot()),
                middleware: self.middleware_spec(),
                ..LoopOptions::default()
            },
        );
        let task = {
            let tasks = self.tasks.lock().expect("task graph poisoned");
            tasks.get(&crate::tasks::TaskId::new(resume.active_task_id.clone())).cloned()
        }
        .ok_or_else(|| {
            OrchestratorError::InvalidState(format!(
                "resume references unknown active task {}",
                resume.active_task_id
            ))
        })?;
        let validation_task = task.clone();
        let validation_sink = sink.clone();
        let validation_client = client.clone();
        let validation_cancel = cancel.clone();
        let outcome = engine
            .run_transcript(
                &mut transcript,
                TranscriptRunRequest {
                    session_id: session_id.clone(),
                    sink,
                    client,
                    cancel,
                    task,
                    steer,
                },
            )
            .await;
        if outcome.is_ok()
            && !truncation_flag.load(std::sync::atomic::Ordering::Relaxed)
            && let Some(runtime) = full_runtime
        {
            self.commit_runtime_plane(&session_id, &runtime);
        }
        match outcome {
            Ok(result) => {
                let post_validation_log =
                    execution_log.lock().expect("execution log poisoned").clone();
                let validation = self
                    .run_post_write_validation(
                        post_validation_log,
                        &validation_task,
                        validation_sink.clone(),
                        validation_client.clone(),
                        validation_cancel.clone(),
                    )
                    .await?;
                self.run_bounded_repair(RepairRunRequest {
                    ctx: &ctx,
                    task: &validation_task,
                    execution_log,
                    validation,
                    sink: validation_sink,
                    client: validation_client,
                    cancel: validation_cancel,
                    prompt: Some(repair_prompt),
                    session_id: &session_id,
                    provider,
                })
                .await?;
                self.checkpoints.delete_session(&session_id);
                Ok(TurnOutcome::Completed(result))
            }
            Err(OrchestratorError::Cancellation) => {
                self.checkpoints.delete_session(&session_id);
                Err(OrchestratorError::Cancellation)
            }
            Err(OrchestratorError::DeadlineExceeded(detail)) => {
                Ok(TurnOutcome::Interrupted(self.interruption_for(
                    &session_id,
                    RecoverableFault::Deadline,
                    detail,
                    Some(resume.resumed_count + 1),
                )?))
            }
            Err(OrchestratorError::Timeout(detail)) => {
                Ok(TurnOutcome::Interrupted(self.interruption_for(
                    &session_id,
                    RecoverableFault::Deadline,
                    detail,
                    Some(resume.resumed_count + 1),
                )?))
            }
            Err(error) => Err(error),
        }
    }
    /// Builds a [`RecoverableInterruption`] from the session's latest
    /// checkpoint, recording the interruption event.
    pub(super) fn interruption_for(
        &self,
        session_id: &str,
        fault: RecoverableFault,
        detail: String,
        resumed_count_hint: Option<u32>,
    ) -> Result<RecoverableInterruption, OrchestratorError> {
        let latest = self.checkpoints.load_latest(session_id)?;
        let interruption = RecoverableInterruption::from_checkpoint(
            fault,
            detail,
            None,
            None,
            latest.as_ref().map(|(id, checkpoint)| (id.as_str(), checkpoint)),
        );
        let interruption = match resumed_count_hint {
            Some(count) => RecoverableInterruption { resumed_count: count, ..interruption },
            None => interruption,
        };
        self.events.record(OrchestratorEvent::TurnInterrupted {
            session_id: session_id.to_string(),
            fault: fault.as_str().to_string(),
            safe_resume: interruption.safe_resume,
            resumed_count: interruption.resumed_count,
        });
        Ok(interruption)
    }
    /// Same as [`OrchestratorRuntime::run_turn`] but records every loop
    /// decision into `events`; used by tests to assert stable decision
    /// sequences.
    pub(crate) async fn run_turn_recording(
        &self,
        ctx: PromptContext,
        sink: UpdateSink,
        client: ClientBridge,
        cancel: watch::Receiver<bool>,
        events: EventRecorder,
    ) -> Result<PromptResult, OrchestratorError> {
        self.run_turn_recording_with_prompt(ctx, sink, client, cancel, events, None).await
    }
    pub(super) async fn run_turn_recording_with_prompt(
        &self,
        ctx: PromptContext,
        sink: UpdateSink,
        client: ClientBridge,
        cancel: watch::Receiver<bool>,
        events: EventRecorder,
        prompt: Option<PromptBundle>,
    ) -> Result<PromptResult, OrchestratorError> {
        // Agent-advertised slash commands arrive as ordinary prompt text;
        // `/compact` takes the compaction path before any task or tool work.
        let prompt_text = prompt_text(&ctx);
        if let Some(command) = parse_slash_command(&prompt_text)
            && command.name == COMPACT_COMMAND_NAME
        {
            return self
                .run_compact_turn_recording(CompactTurnRequest {
                    ctx,
                    sink,
                    cancel,
                    instructions: command.instructions,
                    prompt,
                    recent_messages: Vec::new(),
                    events,
                    nested: false,
                })
                .await;
        }
        self.subagents.synthesis().reset();
        let (title, description) = task_summary(&ctx);
        let task =
            { self.tasks.lock().expect("task graph poisoned").create_root(&title, &description) };
        // Keep the client's plan view in sync with the active plan source.
        sink.plan_replace(self.plan_entries_for_emission()).map_err(|error| {
            OrchestratorError::InvalidState(format!("plan emission failed: {error}"))
        })?;
        self.run_loop_with_options(LoopTurnRequest {
            ctx,
            sink,
            client,
            cancel,
            task,
            prompt,
            history: Vec::new(),
            history_ids: Vec::new(),
            task_context: None,
            events,
            options: LoopOptions {
                graph: Some(self.tasks.clone()),
                plan: Some(self.todo_plan.clone()),
                session_title: Some(self.pending_title.clone()),
                read_only_tools: self.read_only_tools(),
                available_models: self.models.advertised(),
                model_id: Some(DEFAULT_MODEL_ID.to_string()),
                reasoning_effort: self.selected_reasoning_effort(),
                session_context: Some(self.session_context_snapshot()),
                middleware: self.middleware_spec(),
                ..LoopOptions::default()
            },
        })
        .await
    }
    /// Shared turn runner: builds the engine from `options` and runs one
    /// bounded turn over the prompt with the given prompt planes.  The
    /// wall-clock deadline is re-anchored to this turn's slice (a runtime
    /// may idle between turns for longer than one timeout).
    pub(super) async fn run_loop_with_options(
        &self,
        request: LoopTurnRequest,
    ) -> Result<PromptResult, OrchestratorError> {
        let LoopTurnRequest {
            ctx,
            sink,
            client,
            cancel,
            task,
            prompt,
            history,
            history_ids,
            task_context,
            events,
            options,
        } = request;
        self.budget
            .lock()
            .expect("budget tracker poisoned")
            .reset_deadline(self.config.turn_timeout);
        let memory = self.memory.lock().expect("memory store poisoned").compact_context();
        let model = self.model_for_turn()?;
        let policy = self.policy();
        let mut options = options;
        // Usage aggregation is a runtime-owned counter store; the loop writes
        // per-model totals into it without holding content.
        options.metrics = Some(self.metrics.clone());
        let truncation_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        options.truncation_flag = Some(truncation_flag.clone());
        options.transcript_out = Some(self.last_turn_transcript.clone());
        options.transcript_ids_out = Some(self.last_turn_transcript_ids.clone());
        if options.workspace_instructions.is_none() {
            options.workspace_instructions = self.workspace_instruction_tracker();
        }
        if options.depth == 0 && options.subagent_synthesis.is_none() {
            options.subagent_synthesis = Some(self.subagents.synthesis());
        }
        if options.background_jobs.is_none() {
            options.background_jobs = Some(self.background_jobs.clone());
        }
        if options.decisions.is_none() {
            options.decisions = Some(self.decisions.clone());
        }
        if options.approval_classifier.is_none() {
            options.approval_classifier = self.approval_classifier();
        }
        let session_id = ctx.session_id.to_string();
        if options.compaction_checkpoint.is_none() {
            options.compaction_checkpoint = self
                .compaction_checkpoints
                .lock()
                .expect("compaction checkpoint map poisoned")
                .get(&session_id)
                .cloned();
        }
        if let Some(store) = &self.session_logs {
            options.session_log = Some(store.log_for(&session_id));
            options.plane_id_cache = Some(self.plane_id_cache(&session_id));
        }
        if options.depth == 0 && self.config.stop_gate.enabled {
            options.stop_gate = Some(self.config.stop_gate.bounded());
        }
        // Root turns advertise model-callable compaction when the runtime is
        // shared. The hook owns a strong handle so the compaction model call
        // can run inside the loop while the turn is active.
        if options.compact_tool.is_none()
            && options.depth == 0
            && options.visible_tool_names.is_none()
        {
            options.compact_tool = self.build_compact_tool_hook(&ctx.session_id, &sink, &cancel);
        }
        let engine = LoopEngine::new(
            self.config_for_turn(),
            model,
            self.tools.clone(),
            self.budget.clone(),
            policy,
            events,
            options,
        );
        let mut context = TurnSystemContext {
            history,
            history_ids,
            memory,
            task_context,
            ..TurnSystemContext::default()
        };
        let mut full_runtime = None;
        if let Some(prompt) = prompt {
            context.stable = (!prompt.stable.trim().is_empty()).then_some(prompt.stable);
            context.global = prompt.global;
            context.workspace = prompt.workspace;
            context.prompt_instructions = prompt.prompt_instructions;
            context.mcp = prompt.mcp;
            if let Some(runtime) = prompt.runtime {
                let (plane, retained) = self.runtime_plane(&session_id, &runtime);
                context.runtime = Some(plane);
                context.retained_runtime = retained;
                full_runtime = Some(runtime);
            }
        }
        let result = engine.run_with_system_context(ctx, sink, client, cancel, task, context).await;
        if result.is_ok()
            && !truncation_flag.load(std::sync::atomic::Ordering::Relaxed)
            && let Some(runtime) = full_runtime
        {
            self.commit_runtime_plane(&session_id, &runtime);
        }
        result
    }

    /// Builds the runtime-owned hook powering mid-turn `compact` tool calls
    /// and proactive mid-turn auto-compaction when the runtime is shared.
    pub(super) fn build_compact_tool_hook(
        &self,
        session_id: &ee_agent_protocol::SessionId,
        sink: &UpdateSink,
        cancel: &watch::Receiver<bool>,
    ) -> Option<CompactToolHook> {
        let runtime = self.self_ref.get().and_then(std::sync::Weak::upgrade)?;
        let compact_sink = sink.clone();
        let compact_cancel = cancel.clone();
        let compact_session = session_id.clone();
        let compact_events = self.events.clone();
        Some(CompactToolHook::new(move |history, instructions| {
            let runtime = runtime.clone();
            let sink = compact_sink.clone();
            let cancel = compact_cancel.clone();
            let session = compact_session.clone();
            let events = compact_events.clone();
            Box::pin(async move {
                let compact_ctx = PromptContext::new(session, Vec::new());
                runtime
                    .run_compact_turn_recording(CompactTurnRequest {
                        ctx: compact_ctx,
                        sink,
                        cancel,
                        instructions,
                        prompt: None,
                        recent_messages: history,
                        events,
                        nested: true,
                    })
                    .await
                    .map(|_| CompactToolOutcome {
                        report: "Session compacted; continuation summary stored in session memory."
                            .to_string(),
                        memory_context: runtime.memory().compact_context(),
                    })
                    .map_err(|error| error.to_string())
            })
        }))
    }

    /// Builds a per-turn tracker for nested workspace instruction discovery
    /// when the provider adapter recorded the session scope.
    pub(super) fn workspace_instruction_tracker(
        &self,
    ) -> Option<Arc<Mutex<crate::prompt::workspace::WorkspaceInstructionTracker>>> {
        let (cwd, roots) = self.workspace_scope()?;
        Some(Arc::new(Mutex::new(
            crate::prompt::workspace::WorkspaceInstructionTracker::with_seen(
                &cwd,
                &roots,
                self.workspace_instruction_seen.clone(),
                self.workspace_instruction_known.clone(),
            ),
        )))
    }
}
