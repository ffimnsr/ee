//! Provider-adapter tests: lifecycle.
use super::*;

#[tokio::test]
async fn provider_adapter_initialize_metadata_through_memory_transport() {
    let model = Arc::new(FakeModel::new(Vec::new()));
    let provider = OrchestratorProvider::new(OrchestratorProviderConfig::default(), model);
    let (handle, task) = spawn_server(provider);

    handle.send(request(1, "initialize", json!({ "protocolVersion": 1 })));
    let result = request_result(handle.next_frame().await);
    assert_eq!(result["protocolVersion"], 1);
    assert_eq!(result["agentInfo"]["name"], DEFAULT_IMPLEMENTATION_NAME);
    assert_eq!(result["agentInfo"]["title"], DEFAULT_IMPLEMENTATION_TITLE);
    assert_eq!(
        result["agentInfo"]["version"],
        env!("CARGO_PKG_VERSION"),
        "version comes from the adapter crate"
    );
    assert_eq!(result["agentCapabilities"]["loadSession"], true);
    assert!(handle.outbound().is_empty(), "no further frames");

    handle.shutdown(task).await;
}

#[tokio::test]
async fn new_session_records_project_and_client_affinity() {
    let provider = OrchestratorProvider::new(
        OrchestratorProviderConfig::default(),
        Arc::new(FakeModel::new(Vec::new())),
    );
    let init = provider.new_session(NewSessionContext::new("/work")).await.expect("session");
    let session_id = init.session_id.to_string();

    let context = {
        let sessions = provider.sessions.lock().expect("sessions");
        sessions.get(&session_id).expect("session is registered").runtime.session_context_snapshot()
    };
    assert_eq!(context.session_id, session_id);
    assert!(context.parent_session_id.is_none(), "a root session has no parent");
    assert!(
        context.project_id.as_deref().is_some_and(|id| id.starts_with("proj_")),
        "the project id is hashed, never the path"
    );
    assert!(context.client_name.is_some(), "the ACP implementation name is the client name");
    assert_eq!(context.affinity(), session_id);
}

#[tokio::test]
async fn provider_adapter_new_session_creates_orchestrator_state() {
    let model = Arc::new(FakeModel::new(Vec::new()));
    let provider = OrchestratorProvider::new(OrchestratorProviderConfig::default(), model.clone());
    let probe = provider.clone();
    let (handle, task) = spawn_server(provider);

    handle.send(request(1, "session/new", session_new_params("/work")));
    let result = request_result(handle.next_frame().await);
    assert_eq!(result["sessionId"], "session-1", "monotonic provider id");
    assert_eq!(result["modes"]["currentModeId"], "ask");
    assert_eq!(
        result["modes"]["availableModes"]
            .as_array()
            .expect("mode list")
            .iter()
            .map(|mode| mode["id"].as_str().expect("mode id"))
            .collect::<Vec<_>>(),
        vec!["ask", "write", "plan"]
    );

    let (tasks, memory) = probe.session_state("session-1").expect("session state exists");
    assert_eq!(tasks.len(), 0, "fresh task graph");
    assert!(memory.is_empty(), "fresh memory store");

    handle.shutdown(task).await;
}

#[test]
fn ask_and_plan_share_tool_policy_and_only_plan_adds_planning() {
    let base = PolicyEngine::default();
    let ask = mode_policy(&base, &SessionModeId::new(ASK_MODE_ID)).expect("ask policy");
    let plan = mode_policy(&base, &SessionModeId::new(PLAN_MODE_ID)).expect("plan policy");
    let write = mode_policy(&base, &SessionModeId::new(WRITE_MODE_ID)).expect("write policy");

    assert_eq!(ask.policy(), plan.policy(), "ask and plan share one tool policy");
    assert!(!ask.policy().allow_write);
    assert!(!ask.policy().allow_execute);
    assert!(!ask.policy().allow_delegate);
    assert!(!ask.policy().allow_host_approved_side_effects);
    assert_eq!(write.policy(), base.policy(), "write preserves the base policy");
    assert!(
        mode_policy(&base, &SessionModeId::new("review")).is_err(),
        "the built-in adapter rejects unadvertised modes"
    );
}

#[tokio::test]
async fn provider_adapter_mode_switch_enforces_effective_tool_policy() {
    use crate::tools::{SideEffectClass, ToolDefinition};

    let provider = OrchestratorProvider::new(
        OrchestratorProviderConfig::default(),
        Arc::new(FakeModel::new(Vec::new())),
    );
    let init =
        provider.new_session(NewSessionContext::new("/work")).await.expect("creates session");
    let session_id = init.session_id;
    let tool = |class| ToolDefinition::new("test", "test").side_effect_class(class);

    let (mode, policy) = provider.session_mode_policy(&session_id.to_string()).expect("state");
    assert_eq!(mode, SessionModeId::new(ASK_MODE_ID));
    assert!(
        policy.check(&tool(SideEffectClass::Read), Default::default()).allow,
        "ask allows reads"
    );
    for class in [SideEffectClass::Write, SideEffectClass::Execute, SideEffectClass::Delegate] {
        assert!(!policy.check(&tool(class), Default::default()).allow, "ask denies {class:?}");
    }
    assert!(
        !policy.check(&tool(SideEffectClass::Write).host_approval(), Default::default()).allow,
        "ask denies host-approved writes before the editor gate"
    );

    provider
        .set_mode(SetModeContext::new(session_id.clone(), PLAN_MODE_ID))
        .await
        .expect("switches to plan");
    let (mode, policy) = provider.session_mode_policy(&session_id.to_string()).expect("state");
    assert_eq!(mode, SessionModeId::new(PLAN_MODE_ID));
    assert!(policy.check(&tool(SideEffectClass::Read), Default::default()).allow);
    for class in [SideEffectClass::Write, SideEffectClass::Execute, SideEffectClass::Delegate] {
        assert!(!policy.check(&tool(class), Default::default()).allow, "plan denies {class:?}");
    }
    assert!(
        !policy.check(&tool(SideEffectClass::Execute).host_approval(), Default::default()).allow,
        "plan denies host-approved execution before the editor gate"
    );

    provider
        .set_mode(SetModeContext::new(session_id.clone(), WRITE_MODE_ID))
        .await
        .expect("switches to write");
    let (mode, policy) = provider.session_mode_policy(&session_id.to_string()).expect("state");
    assert_eq!(mode, SessionModeId::new(WRITE_MODE_ID));
    assert!(policy.check(&tool(SideEffectClass::Read), Default::default()).allow);
    assert!(
        policy.check(&tool(SideEffectClass::Write).host_approval(), Default::default()).allow,
        "write preserves host approval routing"
    );
}

#[tokio::test]
async fn provider_adapter_mode_switch_preserves_model_conversation() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().text("I can create that file after write mode is enabled").completed(),
        ModelResponse::new().text("implemented").completed(),
    ]));
    let provider = OrchestratorProvider::new(OrchestratorProviderConfig::default(), model.clone());
    let (handle, task) = spawn_server(provider);
    let session_id = new_session(&handle, 1).await;

    handle.send(request(
        2,
        "session/prompt",
        prompt_params(&session_id, "create a long HTML file in test_assets"),
    ));
    let (frame, _) = next_response_with_updates(&handle).await;
    assert_eq!(request_result(frame)["stopReason"], "end_turn");

    handle.send(request(
        3,
        "session/set_mode",
        json!({ "sessionId": session_id, "modeId": WRITE_MODE_ID }),
    ));
    assert_eq!(request_result(handle.next_frame().await), json!({}));

    handle.send(request(4, "session/prompt", prompt_params(&session_id, "implement it")));
    let (frame, _) = next_response_with_updates(&handle).await;
    assert_eq!(request_result(frame)["stopReason"], "end_turn");

    let requests = model.requests();
    assert_eq!(requests.len(), 2, "one model call per completed prompt");
    let conversation = requests[1]
        .transcript
        .iter()
        .filter(|message| {
            matches!(message.role, ModelRole::User | ModelRole::Assistant)
                && !message.metadata.contains_key("ee_prompt")
        })
        .map(|message| (message.role, message.text_content()))
        .collect::<Vec<_>>();
    assert_eq!(
        conversation,
        vec![
            (ModelRole::User, "create a long HTML file in test_assets".to_string()),
            (
                ModelRole::Assistant,
                "I can create that file after write mode is enabled".to_string(),
            ),
            (ModelRole::User, "implement it".to_string()),
        ],
        "mode switch must keep prior user and assistant turns in model context"
    );

    handle.shutdown(task).await;
}

#[tokio::test]
async fn provider_adapter_prompt_runs_loop_and_emits_assistant_update() {
    let model =
        Arc::new(FakeModel::new(vec![ModelResponse::new().text("final answer").completed()]));
    let provider = OrchestratorProvider::new(OrchestratorProviderConfig::default(), model);
    let (handle, task) = spawn_server(provider);
    let session_id = new_session(&handle, 1).await;
    assert_eq!(session_id, "session-1");

    handle.send(request(2, "session/prompt", prompt_params(&session_id, "hello")));
    // MCP diagnostics, plan replacement, model text, host-derived final
    // evidence report, then the unchanged ACP response.
    drain_mcp_diagnostics(&handle).await;
    let frames = handle.next_frames(4).await;
    let RawJsonRpcMessage::Notification(plan) = &frames[0] else {
        panic!("first frame is the plan update, got {:?}", frames[0]);
    };
    assert_eq!(plan.method.as_ref(), "session/update");
    let plan_params = raw_params_to_value(plan.params.clone());
    assert_eq!(plan_params["sessionId"], "session-1");
    assert_eq!(plan_params["update"]["sessionUpdate"], "plan", "plan replacement update");

    let RawJsonRpcMessage::Notification(message) = &frames[1] else {
        panic!("second frame is the message update, got {:?}", frames[1]);
    };
    let message_params = raw_params_to_value(message.params.clone());
    assert_eq!(message_params["sessionId"], "session-1");
    assert_eq!(message_params["update"]["sessionUpdate"], "agent_message_chunk");
    assert!(
        message_params.to_string().contains("final answer"),
        "message chunk carries the assistant text: {message_params}"
    );

    let final_params = raw_params_to_value(match &frames[2] {
        RawJsonRpcMessage::Notification(update) => update.params.clone(),
        other => panic!("third frame is the final response, got {other:?}"),
    });
    assert_eq!(final_params["update"]["messageId"], "ee-final-response-1");
    assert!(
        final_params["update"]["content"]["text"]
            .as_str()
            .is_some_and(|text| text.contains("completion: unverified")),
        "typed final completion report: {final_params}"
    );
    let result = request_result(frames[3].clone());
    assert_eq!(result["stopReason"], "end_turn");

    handle.shutdown(task).await;
}

#[tokio::test]
async fn provider_telemetry_is_opt_in_local_and_records_terminal_state() {
    let model = Arc::new(FakeModel::new(vec![ModelResponse::new().text("done").completed()]));
    let provider = OrchestratorProvider::new(
        OrchestratorProviderConfig {
            telemetry: TelemetryConfig {
                enabled: true,
                max_turns: 2,
                max_events_per_turn: 16,
                max_bytes_per_turn: 4_096,
            },
            ..OrchestratorProviderConfig::default()
        },
        model,
    );
    let probe = provider.clone();
    let (handle, task) = spawn_server(provider);
    let session_id = new_session(&handle, 1).await;
    handle.send(request(2, "session/prompt", prompt_params(&session_id, "hello")));
    let result = request_result(next_response_frame(&handle).await);
    assert_eq!(result["stopReason"], "end_turn");

    let records = probe.export_telemetry_jsonl().expect("exports telemetry");
    assert_eq!(records.lines().count(), 1);
    let record: Value =
        serde_json::from_str(records.lines().next().expect("record")).expect("json");
    assert_eq!(record["turnId"], "turn-1");
    assert_eq!(record["outcome"], "succeeded");
    assert_eq!(record["terminalState"], "unverified");
    assert_eq!(record["summary"]["modelCalls"], 1);
    assert!(!records.contains(&session_id), "telemetry IDs must not contain ACP sessions");
    assert_eq!(record["attribution"]["transport"], "acp");

    handle.shutdown(task).await;
}

#[tokio::test]
async fn provider_adapter_prompt_includes_runtime_context() {
    let model =
        Arc::new(FakeModel::new(vec![ModelResponse::new().text(plan_response("ok")).completed()]));
    let provider = OrchestratorProvider::new(OrchestratorProviderConfig::default(), model.clone());
    let probe = provider.clone();
    let (handle, task) = spawn_server(provider);

    handle.send(request(
        1,
        "session/new",
        session_new_params_with_additional("/work/project", &["/shared/lib"]),
    ));
    let session_id = request_result(handle.next_frame().await)["sessionId"]
        .as_str()
        .expect("session id")
        .to_string();
    // The provider advertises its initial slash commands and context usage
    // after the session/new response; drain both updates before prompt flows.
    let frame = handle.next_frame().await;
    let RawJsonRpcMessage::Notification(update) = &frame else {
        panic!("expected the available_commands_update, got {frame:?}");
    };
    assert_eq!(
        raw_params_to_value(update.params.clone())["update"]["sessionUpdate"],
        "available_commands_update"
    );
    let usage_frame = handle.next_frame().await;
    let RawJsonRpcMessage::Notification(usage_update) = &usage_frame else {
        panic!("expected the initial usage_update, got {usage_frame:?}");
    };
    assert_eq!(
        raw_params_to_value(usage_update.params.clone())["update"]["sessionUpdate"],
        "usage_update"
    );
    handle.send(request(
        2,
        "session/set_mode",
        json!({ "sessionId": session_id, "modeId": PLAN_MODE_ID }),
    ));
    assert_eq!(request_result(handle.next_frame().await), json!({}));
    handle.send(request(3, "session/prompt", prompt_params(&session_id, "read .ee.toml")));
    drain_mcp_diagnostics(&handle).await;
    let frames = handle.next_frames(5).await;
    assert_eq!(request_result(frames[4].clone())["stopReason"], "end_turn");

    let requests = model.requests();
    let context = requests[0]
        .transcript
        .iter()
        .map(crate::model::ModelMessage::text_content)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(context.contains("Current working directory: \"/work/project\"."), "{context}");
    assert!(context.contains("- \"/shared/lib\""), "{context}");
    assert!(context.contains("require absolute paths"), "{context}");
    assert!(context.contains("Resolve relative paths"), "{context}");
    assert!(context.contains("You are in plan mode."), "{context}");
    assert!(context.contains("concrete implementation plan"), "{context}");
    assert!(context.contains("## Plan"), "{context}");
    assert!(context.contains("## Validation"), "{context}");
    assert!(context.contains("## Open questions"), "{context}");
    assert!(context.contains("file or symbol"), "{context}");
    assert!(context.contains("observable success criterion"), "{context}");
    assert!(context.contains(PLAN_PAYLOAD_MARKER), "{context}");
    assert!(!context.contains("`write_file` replaces"), "plan mode must not guide writes");
    assert!(
        !context.contains("Run shell commands through `create_terminal`"),
        "plan mode must not guide execution"
    );
    assert!(!context.contains("Use `delegate_task`"), "plan mode must not guide delegation");

    let tasks = probe.session_state(&session_id).expect("session state").0.list();
    assert_eq!(tasks.len(), 2, "compiled plan replaces prompt-only root");
    assert_eq!(tasks[0].title, "plan");
    assert_eq!(tasks[1].title, "Inspect implementation");

    handle.shutdown(task).await;
}

#[tokio::test]
async fn ask_mode_prompt_is_read_only_and_write_mode_guides_writes() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().text("direct answer").completed(),
        ModelResponse::new().text("implemented").completed(),
    ]));
    let policy = PolicyEngine::new(
        crate::policy::ToolPolicy {
            allow_write: true,
            allow_execute: true,
            allow_delegate: true,
            ..crate::policy::ToolPolicy::default()
        }
        .allow_side_effect_subclass(crate::destructive_policy::SideEffectSubclass::Overwrite),
    );
    let provider = OrchestratorProvider::with_policy(
        OrchestratorProviderConfig::default(),
        model.clone(),
        policy,
    );
    let (handle, task) = spawn_server(provider);

    let session_id = new_session(&handle, 1).await;
    handle.send(request(2, "session/prompt", prompt_params(&session_id, "what does this do?")));
    drain_mcp_diagnostics(&handle).await;
    assert_eq!(request_result(next_response_frame(&handle).await)["stopReason"], "end_turn");

    handle.send(request(
        3,
        "session/set_mode",
        json!({ "sessionId": session_id, "modeId": WRITE_MODE_ID }),
    ));
    assert_eq!(request_result(handle.next_frame().await), json!({}));
    handle.send(request(4, "session/prompt", prompt_params(&session_id, "change it")));
    drain_mcp_diagnostics(&handle).await;
    assert_eq!(request_result(next_response_frame(&handle).await)["stopReason"], "end_turn");

    let requests = model.requests();
    let ask = requests[0]
        .transcript
        .iter()
        .map(crate::model::ModelMessage::text_content)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(ask.contains("Current session mode: ask."), "{ask}");
    assert!(!ask.contains("`write_file` replaces"), "ask mode must not guide writes: {ask}");
    assert!(
        !ask.contains("Run shell commands through `create_terminal`"),
        "ask mode must not guide execution: {ask}"
    );
    assert!(!ask.contains("Use `delegate_task`"), "ask mode must not guide delegation: {ask}");

    let write = requests[1]
        .transcript
        .iter()
        .map(crate::model::ModelMessage::text_content)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(write.contains("Current session mode: write."), "{write}");
    assert!(write.contains("`write_file` replaces the whole file"), "{write}");
    let write_tools = requests[1].tools.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>();
    assert!(write_tools.contains(&"write_file"), "{write_tools:?}");

    handle.shutdown(task).await;
}

#[tokio::test]
async fn provider_adapter_prompt_executes_tool_through_client_bridge() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().tool_intents(vec![crate::tools::ToolIntent::new(
            "tc-1",
            "read_file",
            json!({ "path": "/tmp/notes.txt" }),
        )]),
        ModelResponse::new().text(plan_response("read it")).completed(),
    ]));
    let provider = OrchestratorProvider::new(OrchestratorProviderConfig::default(), model);
    let (handle, task) = spawn_server(provider);
    let session_id = new_session(&handle, 1).await;

    handle.send(request(
        2,
        "session/set_mode",
        json!({ "sessionId": session_id, "modeId": PLAN_MODE_ID }),
    ));
    assert_eq!(request_result(handle.next_frame().await), json!({}));
    handle.send(request(3, "session/prompt", prompt_params(&session_id, "read a file")));
    // MCP diagnostics, plan, pending tool-call, in-progress tool-call,
    // then the framework-owned fs request.
    drain_mcp_diagnostics(&handle).await;
    let frames = handle.next_frames(4).await;
    let RawJsonRpcMessage::Request(fs_request) = &frames[3] else {
        panic!("fourth frame is the fs request, got {:?}", frames[3]);
    };
    assert_eq!(fs_request.method.as_ref(), "fs/read_text_file");
    let fs_params = raw_params_to_value(fs_request.params.clone());
    assert_eq!(fs_params["path"], "/tmp/notes.txt");
    assert!(matches!(fs_request.id, RequestId::Number(_)), "framework-owned numeric id");

    // Answer the bridge call; the loop appends the observation and asks
    // the model again, streaming the completed tool-call update, then the
    // assistant update, concrete plan replacement, host final response,
    // then the unchanged ACP response.
    handle.send(RawJsonRpcMessage::response(
        fs_request.id.clone(),
        Ok(json!({ "content": "file contents" })),
    ));
    let frames = handle.next_frames(5).await;
    assert_eq!(
        raw_params_to_value(match &frames[0] {
            RawJsonRpcMessage::Notification(update) => update.params.clone(),
            other => panic!("expected completed tool-call update, got {other:?}"),
        })["update"]["sessionUpdate"],
        "tool_call_update",
        "completion update streamed before the response"
    );
    let RawJsonRpcMessage::Notification(message) = &frames[1] else {
        panic!("expected the message update, got {:?}", frames[1]);
    };
    let message_params = raw_params_to_value(message.params.clone());
    assert_eq!(message_params["update"]["sessionUpdate"], "agent_message_chunk");
    assert!(
        message_params.to_string().contains("read it"),
        "message chunk carries the assistant text: {message_params}"
    );
    let plan = raw_params_to_value(match &frames[2] {
        RawJsonRpcMessage::Notification(update) => update.params.clone(),
        other => panic!("expected concrete plan update, got {other:?}"),
    });
    assert_eq!(plan["update"]["sessionUpdate"], "plan");
    assert_eq!(plan["update"]["entries"][1]["content"], "Inspect implementation");
    let final_params = raw_params_to_value(match &frames[3] {
        RawJsonRpcMessage::Notification(update) => update.params.clone(),
        other => panic!("expected final completion update, got {other:?}"),
    });
    assert_eq!(final_params["update"]["messageId"], "ee-final-response-1");
    let result = request_result(frames[4].clone());
    assert_eq!(result["stopReason"], "end_turn");

    handle.shutdown(task).await;
}

#[tokio::test]
async fn provider_adapter_cancel_stops_active_turn() {
    let calls = Arc::new(Mutex::new(0usize));
    let model = Arc::new(CancelAwaitingModel { calls: calls.clone() });
    let provider = OrchestratorProvider::new(OrchestratorProviderConfig::default(), model);
    let (handle, task) = spawn_server(provider);
    let session_id = new_session(&handle, 1).await;

    handle.send(request(2, "session/prompt", prompt_params(&session_id, "blocking prompt")));
    drain_mcp_diagnostics(&handle).await;
    let _plan = handle.next_frame().await; // plan update proves the turn started
    wait_until(|| *calls.lock().expect("calls poisoned") == 1).await;

    handle.send(notification("session/cancel", json!({ "sessionId": session_id })));
    let result = request_result(handle.next_frame().await);
    assert_eq!(result["stopReason"], "cancelled", "deterministic cancelled result");
    assert_eq!(*calls.lock().expect("calls poisoned"), 1, "no second model call");
    assert!(handle.outbound().is_empty(), "no updates after cancellation");

    handle.shutdown(task).await;
}

#[tokio::test]
async fn provider_adapter_close_removes_session_state() {
    let model = Arc::new(FakeModel::new(Vec::new()));
    let provider = OrchestratorProvider::new(OrchestratorProviderConfig::default(), model);
    let probe = provider.clone();
    let (handle, task) = spawn_server(provider);
    let session_id = new_session(&handle, 1).await;
    assert!(probe.session_state(&session_id).is_some());

    handle.send(request(2, "session/close", json!({ "sessionId": session_id })));
    let result = request_result(handle.next_frame().await);
    assert_eq!(result, json!({}));
    assert!(probe.session_state(&session_id).is_none(), "live state removed");
    assert!(probe.has_persisted_state(&session_id), "state persisted for load");

    // The framework store no longer knows the session either.
    handle.send(request(3, "session/prompt", prompt_params(&session_id, "hello")));
    let error = request_error(handle.next_frame().await);
    assert!(error.message.contains("session"), "unknown session rejected");

    handle.shutdown(task).await;
}

#[tokio::test]
async fn provider_adapter_load_session_restores_persisted_state() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().text("first turn").completed(),
        ModelResponse::new().text("second turn").completed(),
    ]));
    let provider = OrchestratorProvider::new(OrchestratorProviderConfig::default(), model);
    let probe = provider.clone();
    let (handle, task) = spawn_server(provider);
    let session_id = new_session(&handle, 1).await;

    // One turn creates a root task; closing persists the task graph.
    handle.send(request(2, "session/prompt", prompt_params(&session_id, "hello")));
    drain_mcp_diagnostics(&handle).await;
    handle.next_frames(4).await; // plan, model message, final response, response
    assert_eq!(probe.session_state(&session_id).expect("state").0.len(), 1);
    handle.send(request(3, "session/close", json!({ "sessionId": session_id })));
    let _ = request_result(handle.next_frame().await);

    // Durable load restores only mode metadata. Transcript, task text,
    // memory, and tool data are not persisted or replayed.
    handle.send(request(
        4,
        "session/load",
        json!({
            "sessionId": session_id,
            "cwd": "/work",
            "additionalDirectories": [],
            "mcpServers": [],
        }),
    ));
    let frames = handle.next_frames(3).await;
    let RawJsonRpcMessage::Notification(commands) = &frames[0] else {
        panic!("expected available commands update, got {:?}", frames[0]);
    };
    assert_eq!(
        raw_params_to_value(commands.params.clone())["update"]["sessionUpdate"],
        "available_commands_update"
    );
    let RawJsonRpcMessage::Notification(usage) = &frames[1] else {
        panic!("expected usage update, got {:?}", frames[1]);
    };
    assert_eq!(
        raw_params_to_value(usage.params.clone())["update"]["sessionUpdate"],
        "usage_update"
    );
    let result = request_result(frames[2].clone());
    assert_eq!(result["modes"]["currentModeId"], ASK_MODE_ID);
    assert_eq!(probe.session_state(&session_id).expect("restored state").0.len(), 0);

    handle.send(request(5, "session/prompt", prompt_params(&session_id, "again")));
    drain_mcp_diagnostics(&handle).await;
    let frames = handle.next_frames(4).await;
    assert_eq!(request_result(frames[3].clone())["stopReason"], "end_turn");
    assert_eq!(
        probe.session_state(&session_id).expect("state").0.len(),
        1,
        "new turn starts with a fresh durable-session runtime"
    );

    handle.shutdown(task).await;
}

#[tokio::test]
async fn durable_session_load_replays_the_logged_transcript() {
    let temp = tempfile::tempdir().expect("temp");
    let mut config = OrchestratorProviderConfig::default();
    config.orchestrator.session_log.dir = Some(temp.path().join("logs"));
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().text("first turn").completed(),
        ModelResponse::new().text("second turn").completed(),
    ]));
    let provider = OrchestratorProvider::new(config, model.clone());
    let probe = provider.clone();
    let (handle, task) = spawn_server(provider);
    let session_id = new_session(&handle, 1).await;

    handle.send(request(2, "session/prompt", prompt_params(&session_id, "hello")));
    drain_mcp_diagnostics(&handle).await;
    handle.next_frames(4).await;
    handle.send(request(3, "session/close", json!({ "sessionId": session_id })));
    let _ = request_result(handle.next_frame().await);

    handle.send(request(
        4,
        "session/load",
        json!({
            "sessionId": session_id,
            "cwd": "/work",
            "additionalDirectories": [],
            "mcpServers": [],
        }),
    ));
    // Durable log replay emits the replayed user/assistant chunks, commands
    // update, initial usage update, and the load response.
    let frames = handle.next_frames(5).await;
    assert!(
        frames.iter().any(|frame| {
            matches!(frame, RawJsonRpcMessage::Notification(notification)
                if raw_params_to_value(notification.params.clone())["update"]["sessionUpdate"]
                    == "agent_message_chunk")
        }),
        "durable load replays logged assistant text: {frames:?}"
    );
    assert!(probe.session_state(&session_id).is_some());

    handle.send(request(5, "session/prompt", prompt_params(&session_id, "again")));
    drain_mcp_diagnostics(&handle).await;
    let _ = handle.next_frames(4).await;
    let requests = model.requests();
    let last = requests.last().expect("second prompt request");
    let transcript =
        last.transcript.iter().map(|message| message.text_content()).collect::<Vec<_>>().join("\n");
    assert!(transcript.contains("hello"), "restored user text: {transcript}");
    assert!(transcript.contains("first turn"), "restored assistant text: {transcript}");

    handle.shutdown(task).await;
}

#[tokio::test]
async fn configured_remote_instructions_reach_the_model_once_per_session() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::prompt::{RemoteInstructionBody, RemoteInstructionFetcher};

    let fetches = Arc::new(AtomicUsize::new(0));
    let counter = fetches.clone();
    let mut config = OrchestratorProviderConfig::default();
    config.orchestrator.instructions = crate::config::InstructionSourceConfig {
        remote_urls: vec![String::from("https://example.com/AGENTS.md")],
        offline: false,
    };
    config.remote_instruction_fetcher = Some(RemoteInstructionFetcher::new(move |_url| {
        let counter = counter.clone();
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(RemoteInstructionBody {
                content: String::from("remote authority rule"),
                truncated: false,
            })
        })
    }));
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().text("first").completed(),
        ModelResponse::new().text("second").completed(),
    ]));
    let provider = OrchestratorProvider::new(config, model.clone());
    let (handle, task) = spawn_server(provider);
    let session_id = new_session(&handle, 1).await;

    for (id, text) in [(2, "one"), (3, "two")] {
        handle.send(request(id, "session/prompt", prompt_params(&session_id, text)));
        let (frame, _) = next_response_with_updates(&handle).await;
        assert_eq!(request_result(frame)["stopReason"], "end_turn");
    }

    let requests = model.requests();
    assert_eq!(requests.len(), 2, "one model call per prompt");
    assert!(
        requests[0]
            .transcript
            .iter()
            .any(|message| message.text_content().contains("remote authority rule")),
        "remote instruction reaches the prompt payload"
    );
    assert_eq!(
        fetches.load(Ordering::SeqCst),
        1,
        "a configured URL is fetched once per session, not once per turn"
    );

    handle.shutdown(task).await;
}
