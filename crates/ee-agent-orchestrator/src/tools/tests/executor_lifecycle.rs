use super::*;

#[derive(Debug)]
struct FixedRisk(crate::approval_classifier::RiskLevel);

impl crate::approval_classifier::ApprovalRiskClassifier for FixedRisk {
    fn model_id(&self) -> &str {
        "test-fast"
    }

    fn classify(
        &self,
        _candidate: &crate::approval_classifier::ApprovalCandidate,
    ) -> crate::model::ModelFuture<
        Result<
            crate::approval_classifier::ClassifierVerdict,
            crate::approval_classifier::ApprovalClassifierError,
        >,
    > {
        let risk = self.0;
        Box::pin(async move {
            Ok(crate::approval_classifier::ClassifierVerdict {
                risk,
                reason: String::from("test verdict"),
            })
        })
    }
}

fn classifier_executor(
    risk: crate::approval_classifier::RiskLevel,
) -> (
    Arc<Mutex<ToolRegistry>>,
    Arc<Mutex<crate::decision_log::DecisionLog>>,
    EventRecorder,
    ToolExecutor,
) {
    let config = OrchestratorConfig::default();
    let tools = Arc::new(Mutex::new(ToolRegistry::new()));
    let budget = Arc::new(Mutex::new(BudgetTracker::new(&config)));
    let decisions = Arc::new(Mutex::new(crate::decision_log::DecisionLog::default()));
    let events = EventRecorder::new();
    let executor = ToolExecutor::new(
        config,
        tools.clone(),
        budget,
        PolicyEngine::default(),
        0,
        events.clone(),
    )
    .with_approval_classifier(Some(Arc::new(crate::approval_classifier::ApprovalClassifier::new(
        Arc::new(FixedRisk(risk)),
        Duration::from_secs(1),
    ))))
    .with_decisions(Some(decisions.clone()));
    (tools, decisions, events, executor)
}

fn host_approval_write_tool(tools: &Arc<Mutex<ToolRegistry>>) -> Arc<FakeTool> {
    let tool = Arc::new(FakeTool::new(
        ToolDefinition::new("write_file", "writes")
            .side_effect_class(SideEffectClass::Write)
            .host_approval(),
        ToolResult::success("wrote"),
    ));
    tools.lock().expect("registry").register(tool.clone()).expect("registers");
    tool
}

fn approval_codes(decisions: &Arc<Mutex<crate::decision_log::DecisionLog>>) -> Vec<String> {
    decisions
        .lock()
        .expect("decisions")
        .entries()
        .iter()
        .map(|entry| entry.reason_code.clone())
        .collect()
}

#[tokio::test]
async fn approval_classifier_hard_block_denies_without_executing() {
    let (sink, bridge, _rx) = plumbing();
    let (tools, decisions, _events, executor) =
        classifier_executor(crate::approval_classifier::RiskLevel::Low);
    let tool = host_approval_write_tool(&tools);

    let intent = ToolIntent::new("tc-1", "write_file", json!({ "path": ".env" }));
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let result = executor
        .execute(&intent, &sink, &bridge, cancel_rx, &task_fixture(), &[])
        .await
        .expect("executes");

    assert_eq!(result.error_kind, Some(ToolErrorKind::PermissionDenied));
    assert_eq!(tool.call_count(), 0, "hard-blocked calls never execute");
    assert_eq!(approval_codes(&decisions), vec![String::from("approval-denied")]);
}

#[tokio::test]
async fn approval_classifier_low_risk_executes_and_audits() {
    let (sink, bridge, _rx) = plumbing();
    let (tools, decisions, events, executor) =
        classifier_executor(crate::approval_classifier::RiskLevel::Low);
    let tool = host_approval_write_tool(&tools);

    let intent =
        ToolIntent::new("tc-1", "write_file", json!({ "path": "src/lib.rs", "content": "x" }));
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let result = executor
        .execute(&intent, &sink, &bridge, cancel_rx, &task_fixture(), &[])
        .await
        .expect("executes");

    assert!(result.success);
    assert_eq!(tool.call_count(), 1);
    assert_eq!(approval_codes(&decisions), vec![String::from("approval-auto-approved")]);
    assert!(
        !events
            .events()
            .iter()
            .any(|event| matches!(event, OrchestratorEvent::ApprovalRequested { .. })),
        "auto-approved calls skip the approval stage"
    );
}

#[tokio::test]
async fn approval_classifier_medium_risk_keeps_the_host_approval_stage() {
    let (sink, bridge, _rx) = plumbing();
    let (tools, decisions, events, executor) =
        classifier_executor(crate::approval_classifier::RiskLevel::Medium);
    let tool = host_approval_write_tool(&tools);

    let intent =
        ToolIntent::new("tc-1", "write_file", json!({ "path": "src/lib.rs", "content": "x" }));
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let result = executor
        .execute(&intent, &sink, &bridge, cancel_rx, &task_fixture(), &[])
        .await
        .expect("executes");

    assert!(result.success);
    assert_eq!(tool.call_count(), 1);
    assert_eq!(approval_codes(&decisions), vec![String::from("approval-needs-host")]);
    assert!(
        events
            .events()
            .iter()
            .any(|event| matches!(event, OrchestratorEvent::ApprovalRequested { .. })),
        "non-low risk must still report the approval stage"
    );
}

#[tokio::test]
async fn tool_executor_unknown_tool_returns_backend_failure() {
    let (sink, bridge, mut rx) = plumbing();
    let (_tools, _budget, executor) = harness(OrchestratorConfig::default());

    let intent = ToolIntent::new("tc-1", "missing", json!({}));
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let result = executor
        .execute(&intent, &sink, &bridge, cancel_rx, &task_fixture(), &[])
        .await
        .expect("executes");

    assert_eq!(result.error_kind, Some(ToolErrorKind::Backend));
    assert!(result.text_output.contains("unknown tool: missing"));
    let SessionUpdate::ToolCallUpdate(failed) = next_update(&mut rx).await else {
        panic!("expected failed tool update");
    };
    assert_eq!(failed.fields.status, Some(ToolCallStatus::Failed));
}

#[tokio::test]
async fn background_terminal_jobs_register_and_clear() {
    let jobs = Arc::new(crate::background_jobs::BackgroundJobRegistry::new());
    let (_tools, _budget, executor) = harness(OrchestratorConfig::default());
    let executor = executor.with_background_jobs(Some(jobs.clone()));

    let create = ToolDefinition::new("create_terminal", "creates");
    let create_intent =
        ToolIntent::new("tc-1", "create_terminal", json!({ "command": "cargo build" }));
    executor.track_background_job(
        &create,
        &create_intent,
        &ToolResult::success_structured("ok", json!({ "terminal_id": "term-1" })),
    );
    assert!(jobs.snapshot_text().expect("job tracked").contains("cargo build"));

    let wait = ToolDefinition::new("wait_for_terminal_exit", "waits");
    let wait_intent =
        ToolIntent::new("tc-2", "wait_for_terminal_exit", json!({ "terminal_id": "term-1" }));
    executor.track_background_job(&wait, &wait_intent, &ToolResult::success("exited"));
    assert!(jobs.is_empty(), "foreground wait clears the background job");
}

#[tokio::test]
async fn background_terminal_jobs_track_mcp_command_and_session_tools() {
    let jobs = Arc::new(crate::background_jobs::BackgroundJobRegistry::new());
    let (_tools, _budget, executor) = harness(OrchestratorConfig::default());
    let executor = executor.with_background_jobs(Some(jobs.clone()));

    let create = ToolDefinition::new("ee_terminal_create", "creates");
    let create_intent =
        ToolIntent::new("tc-1", "ee_terminal_create", json!({ "command": "cargo test" }));
    executor.track_background_job(&create, &create_intent, &ToolResult::success("term-cmd"));
    let snapshot = jobs.snapshot_text().expect("command job tracked");
    assert!(snapshot.contains("term-cmd"), "{snapshot}");
    assert!(snapshot.contains("cargo test"), "{snapshot}");

    let open = ToolDefinition::new("ee_terminal_open", "opens");
    let open_intent = ToolIntent::new(
        "tc-2",
        "ee_terminal_open",
        json!({ "command": "/bin/sh", "args": ["-i"], "name": "dev" }),
    );
    executor.track_background_job(&open, &open_intent, &ToolResult::success("term-pty"));
    let snapshot = jobs.snapshot_text().expect("session job tracked");
    assert!(snapshot.contains("term-pty"), "{snapshot}");
    assert!(snapshot.contains("/bin/sh -i"), "{snapshot}");

    let list = ToolDefinition::new("ee_terminal_list", "lists");
    let list_intent = ToolIntent::new("tc-3", "ee_terminal_list", json!({}));
    executor.track_background_job(
        &list,
        &list_intent,
        &ToolResult::success_structured(
            "terminals",
            json!({
                "terminals": [
                    {
                        "terminalId": "term-listed",
                        "kind": "pty",
                        "name": "listed-shell",
                        "command": "/bin/bash",
                        "args": [],
                        "running": true
                    },
                    {
                        "terminalId": "term-exited",
                        "kind": "command",
                        "command": "false",
                        "args": [],
                        "running": false
                    }
                ]
            }),
        ),
    );
    let snapshot = jobs.snapshot_text().expect("listed jobs tracked");
    assert!(snapshot.contains("term-listed"), "{snapshot}");
    assert!(!snapshot.contains("term-exited"), "{snapshot}");

    let wait_long = ToolDefinition::new("ee_terminal_wait_long", "waits");
    let wait_long_intent = ToolIntent::new(
        "tc-4",
        "ee_terminal_wait_long",
        json!({ "terminal_id": "term-cmd", "timeout_ms": 1000 }),
    );
    executor.track_background_job(
        &wait_long,
        &wait_long_intent,
        &ToolResult::success_structured(
            "exited",
            json!({ "completed": true, "exitStatus": { "exitCode": 0 } }),
        ),
    );
    let snapshot = jobs.snapshot_text().expect("remaining jobs");
    assert!(!snapshot.contains("term-cmd"), "{snapshot}");

    let wait_activity = ToolDefinition::new("ee_terminal_wait_activity", "waits");
    let wait_activity_intent = ToolIntent::new(
        "tc-5",
        "ee_terminal_wait_activity",
        json!({ "terminal_id": "term-pty", "timeout_ms": 1000 }),
    );
    executor.track_background_job(
        &wait_activity,
        &wait_activity_intent,
        &ToolResult::success_structured(
            "exit",
            json!({ "activity": "exit", "running": false, "exitStatus": { "exitCode": 0 } }),
        ),
    );
    assert!(!jobs.snapshot_text().expect("remaining jobs").contains("term-pty"));

    let release = ToolDefinition::new("ee_terminal_release", "releases");
    let release_intent =
        ToolIntent::new("tc-6", "ee_terminal_release", json!({ "terminal_id": "term-listed" }));
    executor.track_background_job(&release, &release_intent, &ToolResult::success("released"));
    assert!(jobs.is_empty());
}

#[tokio::test]
async fn tool_executor_timeout_emits_failed_update() {
    let (sink, bridge, mut rx) = plumbing();
    let config = OrchestratorConfig {
        tool_timeouts: crate::config::ToolTimeoutPolicy {
            fast_local_read: Duration::from_millis(50),
            search_and_mcp: Duration::from_millis(50),
            write_and_edit: Duration::from_millis(50),
            terminal_default: Duration::from_millis(50),
            terminal_max: Duration::from_millis(50),
        },
        ..OrchestratorConfig::default()
    };
    let (tools, _budget, executor) = harness(config);
    tools
        .lock()
        .expect("registry")
        .register(Arc::new(SlowTool {
            definition: ToolDefinition::new("slow", "sleeps"),
            delay: Duration::from_millis(200),
        }))
        .expect("registers");

    let intent = ToolIntent::new("tc-1", "slow", json!({}));
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let result = executor
        .execute(&intent, &sink, &bridge, cancel_rx, &task_fixture(), &[])
        .await
        .expect("executes");

    assert_eq!(result.error_kind, Some(ToolErrorKind::Timeout));
    assert!(result.text_output.contains("timed out"));
    assert!(matches!(next_update(&mut rx).await, SessionUpdate::ToolCall(_)));
    assert!(matches!(next_update(&mut rx).await, SessionUpdate::ToolCallUpdate(_)));
    let SessionUpdate::ToolCallUpdate(failed) = next_update(&mut rx).await else {
        panic!("expected failed tool update");
    };
    assert_eq!(failed.fields.status, Some(ToolCallStatus::Failed));
    let timeout_reason_carried = failed
        .fields
        .content
        .as_ref()
        .expect("content")
        .iter()
        .any(|block| {
            matches!(block, ToolCallContent::Content(content) if matches!(&content.content, ContentBlock::Text(text) if text.text.contains("timed out")))
        });
    assert!(timeout_reason_carried);
}

#[tokio::test]
async fn tool_executor_cancelled_result_shapes_failed_update() {
    let (sink, bridge, mut rx) = plumbing();
    let (tools, _budget, executor) = harness(OrchestratorConfig::default());
    tools
        .lock()
        .expect("registry")
        .register(Arc::new(FakeTool::new(
            ToolDefinition::new("cancel_me", "cancels"),
            ToolResult::failure(ToolErrorKind::Cancelled, "backend refused"),
        )))
        .expect("registers");

    let intent = ToolIntent::new("tc-1", "cancel_me", json!({}));
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let result = executor
        .execute(&intent, &sink, &bridge, cancel_rx, &task_fixture(), &[])
        .await
        .expect("executes");

    assert_eq!(result.error_kind, Some(ToolErrorKind::Cancelled));
    assert!(matches!(next_update(&mut rx).await, SessionUpdate::ToolCall(_)));
    assert!(matches!(next_update(&mut rx).await, SessionUpdate::ToolCallUpdate(_)));
    let SessionUpdate::ToolCallUpdate(failed) = next_update(&mut rx).await else {
        panic!("expected failed tool update");
    };
    assert_eq!(failed.fields.status, Some(ToolCallStatus::Failed));
}

#[tokio::test]
async fn tool_executor_cancel_during_run_stops_loop() {
    let (sink, bridge, mut rx) = plumbing();
    let (tools, _budget, executor) = harness(OrchestratorConfig::default());
    tools
        .lock()
        .expect("registry")
        .register(Arc::new(CancelObservingTool {
            definition: ToolDefinition::new("blocking", "blocks until cancelled"),
        }))
        .expect("registers");

    let intent = ToolIntent::new("tc-1", "blocking", json!({}));
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let task = tokio::spawn(async move {
        executor.execute(&intent, &sink, &bridge, cancel_rx, &task_fixture(), &[]).await
    });

    assert!(matches!(next_update(&mut rx).await, SessionUpdate::ToolCall(_)));
    assert!(matches!(next_update(&mut rx).await, SessionUpdate::ToolCallUpdate(_)));
    cancel_tx.send(true).expect("cancels");

    let error = task.await.expect("task joins").expect_err("cancellation stops the loop");
    assert_eq!(error, OrchestratorError::Cancellation);
    assert!(rx.try_recv().is_err(), "no outcome update after cancellation");
}

#[tokio::test]
async fn tool_executor_relative_read_path_fails_without_request() {
    let (sink, bridge, mut rx) = plumbing();
    let (tools, _budget, executor) = harness(OrchestratorConfig::default());
    tools.lock().expect("registry").register_builtins(&SessionId::new("s-1")).expect("builtins");

    let intent = ToolIntent::new("tc-1", "read_file", json!({ "path": "rel/file" }));
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let result = executor
        .execute(&intent, &sink, &bridge, cancel_rx, &task_fixture(), &[])
        .await
        .expect("executes");

    assert_eq!(result.error_kind, Some(ToolErrorKind::InvalidArguments));
    assert!(matches!(next_update(&mut rx).await, SessionUpdate::ToolCall(_)));
    assert!(matches!(next_update(&mut rx).await, SessionUpdate::ToolCallUpdate(_)));
    assert!(matches!(next_update(&mut rx).await, SessionUpdate::ToolCallUpdate(_)));
    assert!(rx.try_recv().is_err(), "relative path must not reach the transport");
}

#[tokio::test]
async fn native_cargo_check_nonzero_exit_is_command_failed() {
    let (_sink, bridge, mut rx) = plumbing();
    let cargo_check = crate::tools::registry::builtin_tools(&SessionId::new("s-1"))
        .into_iter()
        .find(|tool| tool.definition().name == "cargo_check")
        .expect("cargo_check builtin registered");
    let task_bridge = bridge.clone();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let task = tokio::spawn(async move {
        cargo_check
            .execute(
                json!({}),
                task_bridge,
                cancel_rx,
                ToolCallContext {
                    task: task_fixture(),
                    transcript: Vec::new(),
                    events: EventRecorder::new(),
                    scope: None,
                    model_id: None,
                    terminal_wait: TerminalWaitLimits::default(),
                    auto_approved: false,
                    tool_cache: None,
                },
            )
            .await
    });

    let RawJsonRpcMessage::Request(create) = next_client_request(&mut rx).await else {
        panic!("expected terminal create request");
    };
    assert_eq!(create.method.as_ref(), "terminal/create");
    let params = create.params.clone().expect("params").into_value();
    assert_eq!(params["command"], "cargo check --quiet");
    bridge.handle_response(Response::Result {
        id: create.id,
        result: json!({ "terminalId": "term-1" }),
    });

    let RawJsonRpcMessage::Request(wait) = next_client_request(&mut rx).await else {
        panic!("expected terminal wait request");
    };
    assert_eq!(wait.method.as_ref(), "terminal/wait_for_exit");
    bridge.handle_response(Response::Result { id: wait.id, result: json!({ "exitCode": 101 }) });

    let RawJsonRpcMessage::Request(output) = next_client_request(&mut rx).await else {
        panic!("expected terminal output request");
    };
    assert_eq!(output.method.as_ref(), "terminal/output");
    bridge.handle_response(Response::Result {
        id: output.id,
        result: json!({
            "output": "could not resolve host: index.crates.io",
            "truncated": false,
            "exitStatus": { "exitCode": 101 },
        }),
    });

    let RawJsonRpcMessage::Request(release) = next_client_request(&mut rx).await else {
        panic!("expected terminal release request");
    };
    assert_eq!(release.method.as_ref(), "terminal/release");
    bridge.handle_response(Response::Result { id: release.id, result: json!({}) });

    let result = task.await.expect("task joins");
    assert!(!result.success);
    assert_eq!(result.error_kind, Some(ToolErrorKind::CommandFailed));
    assert!(result.text_output.contains("exit: 101"), "{}", result.text_output);
}
