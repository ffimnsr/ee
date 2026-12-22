//! Runtime tests: strategic.
use super::*;

// ── Strategic turn path ────────────────────────────────────────────────

#[tokio::test]
async fn default_strategic_recovery_path_injects_bounded_capability_guidance_and_context() {
    let model = Arc::new(FakeModel::new(vec![ModelResponse::new().text("done").completed()]));
    let runtime = OrchestratorRuntime::new(OrchestratorConfig::default(), model.clone());
    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let fresh = crate::context_planner::ContextFreshness::fresh("rev-1");
    let input = StrategicInput {
        context: Some(crate::context_planner::ContextPlanningInput {
            identity: crate::context_planner::ContextPlanIdentity {
                session_id: "s-1".into(),
                policy_revision: "policy-1".into(),
                workspace_revision: "workspace-1".into(),
                buffer_revision: "buffer-1".into(),
                diagnostics_revision: "diagnostics-1".into(),
                graph_revision: "graph-1".into(),
                checkout_revision: "checkout-1".into(),
            },
            candidates: vec![crate::context_planner::ContextCandidate::new(
                "diagnostic-1",
                crate::context_planner::ContextSource::Diagnostics,
                crate::context_planner::ContextTrustClass::RepositoryContent,
                fresh,
                "type mismatch",
            )],
        }),
        ..StrategicInput::default()
    };
    let outcome = runtime
        .run_turn_strategic_recoverable(
            prompt("inspect the active file"),
            sink,
            client,
            cancel_rx,
            StrategicRecoveryContext::new(
                input,
                PromptBundle { stable: "session facts".into(), ..PromptBundle::default() },
                "provider",
            ),
        )
        .await
        .expect("turn succeeds");
    assert!(matches!(outcome, StrategicTurnOutcome::Completed(_)));
    let request = &model.requests()[0];
    assert_eq!(request.transcript[0].text_content(), "session facts");
    assert!(
        request.transcript.iter().any(|message| message.text_content().contains("Turn guidance:"))
    );
    assert!(request.transcript.iter().any(|message| {
        message.metadata.get("context_source").map(String::as_str) == Some("diagnostics")
    }));
    assert!(
        runtime
            .event_snapshot()
            .iter()
            .any(|event| matches!(event, OrchestratorEvent::StrategySelected { .. }))
    );
}

#[tokio::test]
async fn strategic_turn_selects_strategy_and_emits_decision_event() {
    let model =
        Arc::new(FakeModel::new(vec![ModelResponse::new().text("implemented").completed()]));
    let runtime = OrchestratorRuntime::new(OrchestratorConfig::default(), model);
    let (sink, client, _rx) = plumbing();
    let events = EventRecorder::new();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let turn = runtime
        .run_turn_strategic_recording(
            prompt("implement login across multiple files"),
            StrategicInput::default(),
            sink,
            client,
            cancel_rx,
            events.clone(),
        )
        .await
        .expect("strategic turn succeeds");
    assert_eq!(turn.prompt_result.stop_reason, StopReason::EndTurn);
    assert_eq!(turn.strategy.strategy, crate::strategy::TurnStrategy::PlanThenExecute);
    assert_eq!(
        events.events()[0],
        OrchestratorEvent::StrategySelected {
            strategy: crate::strategy::TurnStrategy::PlanThenExecute,
            reason: crate::strategy::StrategyReason::MultiFileImplementation,
        }
    );
    assert!(turn.final_response.summary.contains("no files changed"));
    assert!(!turn.final_response.validation_passed());
}

#[tokio::test]
async fn strategic_turn_uses_editor_context_before_terminal_evidence() {
    let model =
        Arc::new(FakeModel::new(vec![ModelResponse::new().text("implemented").completed()]));
    let runtime = OrchestratorRuntime::new(OrchestratorConfig::default(), model.clone());
    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let fresh = crate::context_planner::ContextFreshness::fresh("rev-1");
    let context = crate::context_planner::ContextPlanningInput {
        identity: crate::context_planner::ContextPlanIdentity {
            session_id: "s-1".to_string(),
            policy_revision: "policy-1".to_string(),
            workspace_revision: "workspace-1".to_string(),
            buffer_revision: "buffer-1".to_string(),
            diagnostics_revision: "diagnostics-1".to_string(),
            graph_revision: "graph-1".to_string(),
            checkout_revision: "checkout-1".to_string(),
        },
        candidates: vec![
            crate::context_planner::ContextCandidate::new(
                "terminal:1",
                crate::context_planner::ContextSource::TerminalOutput,
                crate::context_planner::ContextTrustClass::TerminalOutput,
                fresh.clone(),
                "terminal probe result",
            ),
            crate::context_planner::ContextCandidate::new(
                "diagnostic:1",
                crate::context_planner::ContextSource::Diagnostics,
                crate::context_planner::ContextTrustClass::RepositoryContent,
                fresh.clone(),
                "type mismatch",
            ),
            crate::context_planner::ContextCandidate::new(
                "buffer:src/lib.rs",
                crate::context_planner::ContextSource::DirtyBuffer,
                crate::context_planner::ContextTrustClass::RepositoryContent,
                fresh,
                "unsaved edit",
            ),
        ],
    };
    let turn = runtime
        .run_turn_strategic(
            prompt("fix the active file"),
            StrategicInput { context: Some(context), ..StrategicInput::default() },
            sink,
            client,
            cancel_rx,
        )
        .await
        .expect("strategic turn succeeds");

    let plan = turn.context_plan.expect("host context planned");
    assert_eq!(
        plan.items.iter().map(|item| item.source).collect::<Vec<_>>(),
        vec![
            crate::context_planner::ContextSource::DirtyBuffer,
            crate::context_planner::ContextSource::Diagnostics,
            crate::context_planner::ContextSource::TerminalOutput,
        ]
    );
    let requests = model.requests();
    assert_eq!(requests.len(), 1, "planned context does not trigger terminal probing");
    let context_messages = requests[0]
        .transcript
        .iter()
        .filter(|message| message.metadata.contains_key("context_source"))
        .collect::<Vec<_>>();
    assert_eq!(context_messages.len(), 3);
    assert_eq!(context_messages[0].metadata["context_source"], "dirty_buffer");
    assert_eq!(context_messages[1].metadata["context_source"], "diagnostics");
    assert_eq!(context_messages[2].metadata["context_source"], "terminal_output");
    assert!(context_messages.iter().all(|message| message.trust.is_untrusted()));
}

#[tokio::test]
async fn strategic_turn_plan_update_precedes_tool_updates() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().tool_intents(vec![ToolIntent::new(
            "tc-1",
            "read_file",
            json!({ "path": "/tmp/x" }),
        )]),
        ModelResponse::new().text("read it").completed(),
    ]));
    let runtime = OrchestratorRuntime::new(OrchestratorConfig::default(), model);
    runtime.register_tool(read_file_tool()).expect("registers read_file");
    let (sink, client, mut rx) = plumbing();
    let events = EventRecorder::new();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let turn = runtime
        .run_turn_strategic_recording(
            prompt("read the file"),
            StrategicInput::default(),
            sink,
            client,
            cancel_rx,
            events,
        )
        .await
        .expect("strategic turn succeeds");
    assert_eq!(turn.strategy.strategy, crate::strategy::TurnStrategy::ToolLoop);
    // The plan update lands before any tool lifecycle update.
    assert!(matches!(next_update(&mut rx).await, SessionUpdate::Plan(_)));
    assert!(matches!(next_update(&mut rx).await, SessionUpdate::ToolCall(_)));
    assert_eq!(turn.final_response.changed_file_count(), 0);
}

#[tokio::test]
async fn strategic_turn_builds_final_response_from_observed_writes() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().tool_intents(vec![ToolIntent::new(
            "tc-1",
            "write_file",
            json!({ "path": "/tmp/out.rs", "content": "fn main() {}" }),
        )]),
        ModelResponse::new().text("done").completed(),
    ]));
    let policy = crate::policy::PolicyEngine::new(crate::policy::ToolPolicy {
        allow_write: true,
        ..crate::policy::ToolPolicy::default()
    });
    let runtime = OrchestratorRuntime::with_policy(OrchestratorConfig::default(), model, policy);
    runtime
        .register_tool(Arc::new(FakeTool::new(
            crate::tools::ToolDefinition::new("write_file", "writes a file")
                .side_effect_class(crate::tools::SideEffectClass::Write),
            crate::tools::ToolResult::success("file written"),
        )))
        .expect("registers write_file");
    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let turn = runtime
        .run_turn_strategic(
            prompt("read the file"),
            StrategicInput::default(),
            sink,
            client,
            cancel_rx,
        )
        .await
        .expect("strategic turn succeeds");
    assert_eq!(turn.final_response.changed_file_count(), 1);
    assert_eq!(turn.final_response.changed_files[0].path, "/tmp/out.rs");
    assert!(turn.final_response.summary.contains("changed files: /tmp/out.rs"));
    assert!(turn.final_response.provenance.contains(&"change:/tmp/out.rs:task-1".to_string()));
}

#[tokio::test]
async fn strategic_turn_respects_cancellation() {
    let model = Arc::new(FakeModel::new(vec![ModelResponse::new().text("x").completed()]));
    let runtime = OrchestratorRuntime::new(OrchestratorConfig::default(), model.clone());
    let (sink, client, _rx) = plumbing();
    let events = EventRecorder::new();
    let (_cancel_tx, cancel_rx) = watch::channel(true);

    let error = runtime
        .run_turn_strategic_recording(
            prompt("hello world"),
            StrategicInput::default(),
            sink,
            client,
            cancel_rx,
            events.clone(),
        )
        .await
        .expect_err("pre-cancelled strategic turn stops");
    assert_eq!(error, OrchestratorError::Cancellation);
    assert_eq!(model.call_count(), 0);
    // The decision was still recorded before execution was blocked.
    assert!(matches!(events.events()[0], OrchestratorEvent::StrategySelected { .. }));
}

#[tokio::test]
async fn non_recovery_strategic_turn_enforces_stop_gate_and_tracks_changed_files() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().tool_intents(vec![crate::tools::ToolIntent::new(
            "tc-write",
            "write_file",
            serde_json::json!({ "path": "/tmp/out.rs" }),
        )]),
        ModelResponse::new().text("done without check").completed(),
        ModelResponse::new().text("still unverified").completed(),
    ]));
    let mut config = OrchestratorConfig::default();
    assert!(!config.recovery.enabled, "exercises run_turn_guided_without_recovery");
    config.stop_gate = crate::stop_gate::StopGateConfig { enabled: true, max_repairs: 1 };
    let policy = crate::policy::PolicyEngine::new(crate::policy::ToolPolicy {
        allow_write: true,
        ..crate::policy::ToolPolicy::default()
    });
    let runtime = OrchestratorRuntime::with_policy(config, model.clone(), policy);
    runtime
        .register_tool(Arc::new(crate::test_support::FakeTool::new(
            crate::tools::ToolDefinition::new("write_file", "writes a file")
                .side_effect_class(crate::tools::SideEffectClass::Write),
            crate::tools::ToolResult::success("written"),
        )))
        .expect("registers write_file");
    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let outcome = runtime
        .run_turn_strategic_recoverable(
            prompt("edit /tmp/out.rs"),
            sink,
            client,
            cancel_rx,
            StrategicRecoveryContext::new(
                StrategicInput::default(),
                PromptBundle::default(),
                "test-provider",
            ),
        )
        .await
        .expect("turn succeeds");

    let StrategicTurnOutcome::Completed(turn) = outcome else {
        panic!("expected completed outcome");
    };
    assert_eq!(turn.prompt_result.stop_reason, StopReason::Refusal);
    assert_eq!(turn.final_response.changed_file_count(), 1);
    assert_eq!(turn.final_response.changed_files[0].path, "/tmp/out.rs");
    assert_eq!(model.requests().len(), 3, "write + stop-gate repair + blocked stop");
    assert!(
        runtime.event_snapshot().iter().any(|event| matches!(
            event,
            OrchestratorEvent::StopGateEvaluated { changed_file_count, .. } if *changed_file_count == 1
        )),
        "StopGate must evaluate writes on non-recovery strategic turns"
    );
}
