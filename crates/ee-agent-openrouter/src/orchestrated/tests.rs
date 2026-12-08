use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ee_agent_orchestrator::{
    BudgetTracker, ModelMessage, ModelRole, OrchestratorConfig, OrchestratorProvider,
    OrchestratorProviderConfig, SideEffectClass, TaskId, TaskNode, ToolDefinition, ToolResult,
};
use ee_agent_protocol::{Error as RpcError, RawJsonRpcMessage, RequestId, Response};
use serde_json::{Value, json};

use super::*;
use crate::config::DEFAULT_API_URL;

fn test_config() -> Config {
    Config {
        dotenv: std::collections::BTreeMap::new(),
        model: String::from("test/model"),
        model_family: None,
        rubber_duck_model: None,
        rubber_duck_model_family: None,
        rubber_duck: ee_agent_orchestrator::RubberDuckConfig::default(),
        api_url: String::from(DEFAULT_API_URL),
        api_kind: crate::config::OpenRouterApiKind::Chat,
        responses_url: String::from(crate::config::DEFAULT_RESPONSES_URL),
        api_key: Some(String::from("sk-test")),
        site_url: None,
        app_title: String::from("ee-test"),
        timeouts: ee_chat_completions::Timeouts::new().with_total(Some(Duration::from_secs(1))),
        system_prompt: String::from("system"),
        reasoning_effort: None,
        compact_retained_tail: 2,
        compact_max_input_bytes: 65_536,
        auto_compact_threshold_percent: 80,
        retry_max_attempts: crate::config::DEFAULT_RETRY_MAX_ATTEMPTS,
        retry_base_delay: std::time::Duration::from_millis(
            crate::config::DEFAULT_RETRY_BASE_DELAY_MS,
        ),
        retry_max_delay: std::time::Duration::from_millis(
            crate::config::DEFAULT_RETRY_MAX_DELAY_MS,
        ),
        checkpoint_dir: None,
        session_log_dir: None,
        session_log_durable: false,
        session_headers: true,
        compaction_mode: ee_agent_orchestrator::CompactionMode::Local,
        file: Default::default(),
        context_window: crate::config::DEFAULT_CONTEXT_WINDOW_TOKENS,
        max_iterations: None,
    }
}

#[test]
fn durable_session_log_dir_is_opt_in_and_propagates() {
    let mut config = test_config();
    let state_dir = PathBuf::from("/tmp/ee-openrouter-session-log-test");

    let in_memory = openrouter_orchestrator_config(&config, state_dir.clone());
    assert!(in_memory.session_log_dir.is_none());
    assert!(in_memory.orchestrator.session_log.dir.is_none());

    let log_root = PathBuf::from("/tmp/ee-openrouter-session-log-root");
    config.session_log_dir = Some(log_root.clone());
    let durable = openrouter_orchestrator_config(&config, state_dir.clone());
    assert_eq!(durable.session_log_dir.as_ref(), Some(&log_root));
    assert_eq!(
        durable.orchestrator.session_log.dir.as_deref(),
        Some(log_root.join("session-log").as_path())
    );

    config.session_log_dir = None;
    config.session_log_durable = true;
    let defaulted = openrouter_orchestrator_config(&config, state_dir.clone());
    assert_eq!(defaulted.session_log_dir.as_ref(), Some(&state_dir));
    assert_eq!(
        defaulted.orchestrator.session_log.dir.as_deref(),
        Some(state_dir.join("session-log").as_path())
    );
}

#[test]
fn workspace_isolation_defaults_under_the_session_state_dir() {
    let state_dir = PathBuf::from("/tmp/ee-openrouter-session-state");
    let isolation = workspace_isolation_config(&BTreeMap::new(), &state_dir);
    assert_eq!(isolation.worktree_root.as_deref(), Some(state_dir.join("worktrees").as_path()));
}

#[test]
fn production_registry_uses_distinct_declared_model_families() {
    let mut config = test_config();
    config.model = "anthropic/root".into();
    config.model_family = Some("anthropic".into());
    config.rubber_duck_model = Some("openai/critic".into());
    config.rubber_duck_model_family = Some("openai".into());

    let (provider, warning) = openrouter_multi_model_provider(
        &config,
        PathBuf::from("/tmp/ee-openrouter-model-registry-test"),
    )
    .expect("provider");
    assert!(warning.is_none());
    let models = provider.registered_models();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, DEFAULT_MODEL_ID);
    assert_eq!(models[0].identity.model_id, "anthropic/root");
    assert_eq!(models[0].identity.family, ModelFamily::Anthropic);
    assert_eq!(models[1].id, RUBBER_DUCK_ROLE);
    assert_eq!(models[1].identity.model_id, "openai/critic");
    assert_eq!(models[1].identity.family, ModelFamily::OpenAi);
    assert_ne!(models[0].identity.family, models[1].identity.family);
}

#[test]
fn unsafe_critic_configuration_degrades_to_root_only() {
    let mut config = test_config();
    config.model_family = Some("anthropic".into());
    config.rubber_duck_model = Some(config.model.clone());
    config.rubber_duck_model_family = Some("anthropic".into());

    let (provider, warning) = openrouter_multi_model_provider(
        &config,
        PathBuf::from("/tmp/ee-openrouter-root-only-test"),
    )
    .expect("root provider remains usable");
    assert_eq!(provider.registered_models().len(), 1);
    assert!(warning.expect("warning").contains("model id must differ"));

    config.rubber_duck_model = Some("anthropic/other".into());
    let (provider, warning) = openrouter_multi_model_provider(
        &config,
        PathBuf::from("/tmp/ee-openrouter-same-family-test"),
    )
    .expect("root provider remains usable");
    assert_eq!(provider.registered_models().len(), 1);
    assert!(warning.expect("warning").contains("family must differ"));

    config.rubber_duck_model = Some("bad model id".into());
    config.rubber_duck_model_family = Some("openai".into());
    let (provider, warning) = openrouter_multi_model_provider(
        &config,
        PathBuf::from("/tmp/ee-openrouter-malformed-critic-test"),
    )
    .expect("malformed critic does not stop root");
    assert_eq!(provider.registered_models().len(), 1);
    assert!(warning.expect("warning").contains("invalid critic model metadata"));
}

#[test]
fn single_model_configuration_reports_critic_unavailable() {
    let config = test_config();
    let (provider, warning) = openrouter_multi_model_provider(
        &config,
        PathBuf::from("/tmp/ee-openrouter-single-model-test"),
    )
    .expect("single-model provider");
    assert_eq!(provider.registered_models().len(), 1);
    assert!(warning.expect("warning").contains("no contrasting model found"));
}

#[test]
fn disabled_critic_skips_role_registration() {
    let mut config = test_config();
    config.rubber_duck.mode = ee_agent_orchestrator::RubberDuckMode::Off;
    config.rubber_duck_model = Some("openai/critic".into());
    config.rubber_duck_model_family = Some("openai".into());

    let (provider, warning) = openrouter_multi_model_provider(
        &config,
        PathBuf::from("/tmp/ee-openrouter-disabled-critic-test"),
    )
    .expect("root provider builds");
    assert_eq!(provider.registered_models().len(), 1);
    assert!(
        provider.registered_models().iter().all(|model| model.id != RUBBER_DUCK_ROLE),
        "EE_CRITIC_ENABLED=0 must skip RUBBER_DUCK_ROLE"
    );
    assert!(warning.is_none(), "a disabled critic does not warn: {warning:?}");
}

#[test]
fn config_debug_redacts_openrouter_api_key() {
    let config = test_config();
    let debug = format!("{config:?}");
    assert!(debug.contains("[redacted]"));
    assert!(!debug.contains("sk-test"));
}

fn sample_transcript() -> Vec<ModelMessage> {
    vec![
        ModelMessage::text(ModelRole::System, "Memory facts:\ncwd: /work"),
        ModelMessage::text(ModelRole::User, "hello"),
        ModelMessage::text(ModelRole::Assistant, "hi there"),
        ModelMessage::tool_result("call_1", ToolResult::success("file contents")),
    ]
}

fn sample_definitions() -> Vec<ToolDefinition> {
    vec![ToolDefinition::new("read_file", "reads a file")
            .side_effect_class(SideEffectClass::Read)
            .input_schema(json!({ "type": "object", "properties": { "path": { "type": "string" } }, "required": ["path"] }))]
}

fn sample_request() -> ModelRequest {
    ModelRequest::new(
        sample_transcript(),
        sample_definitions(),
        BudgetTracker::new(&OrchestratorConfig::default()).snapshot(),
        TaskNode::new(TaskId::new("task-1"), "hello", "hello"),
    )
}

#[test]
fn runtime_effort_overlays_the_profile_reasoning_object() {
    let adapter = OpenRouterModelAdapter::new(test_config()).expect("adapter builds");
    let mut request = sample_request();
    request.reasoning_effort = Some(String::from("high"));
    let request = adapter.with_reasoning_overlay(request);
    assert_eq!(
        request.provider_extensions,
        Some(json!({ "reasoning": { "effort": "high", "enabled": null, "max_tokens": null } }))
    );
    let profile = json!({ "reasoning": { "max_tokens": 4096, "summary": "concise" } });
    let merged = ee_chat_completions::merged_extensions(
        Some(&profile),
        request.provider_extensions.as_ref(),
    )
    .expect("the overlay merges over the startup profile");
    assert_eq!(
        merged["reasoning"],
        json!({ "effort": "high", "summary": "concise" }),
        "a selected effort replaces a startup budget and keeps unrelated keys"
    );

    let mut request = sample_request();
    request.reasoning_effort = Some(String::from("none"));
    let request = adapter.with_reasoning_overlay(request);
    assert_eq!(
        request.provider_extensions,
        Some(json!({ "reasoning": { "enabled": false, "effort": null, "max_tokens": null } }))
    );

    let mut request = sample_request();
    request.reasoning_effort = Some(String::from("ultra"));
    let request = adapter.with_reasoning_overlay(request);
    assert!(
        request.provider_extensions.is_none(),
        "an undeclared effort keeps the startup profile only"
    );
}

#[test]
fn orchestrator_config_advertises_catalog_effort_choices() {
    let mut config = test_config();
    config.model = String::from("anthropic/claude-haiku-5.5");
    let provider = openrouter_orchestrator_config(&config, PathBuf::from("/tmp/ee-effort-test"));
    let control = provider.reasoning_effort.expect("catalog efforts are advertised");
    assert!(control.accepts("high"), "the catalog declares high");
    assert!(!control.accepts("ultra"), "undeclared levels are not offered");
}

#[test]
fn request_body_carries_profile_system_prompt_tools_and_reasoning() {
    let mut config = test_config();
    config.reasoning_effort = Some(String::from("medium"));
    let profile = crate::openrouter::openrouter_profile(&config, &config.model).expect("profile");
    let messages =
        ee_chat_completions::messages_from_transcript(&profile.system_prompt, &sample_transcript());
    let tools = ee_chat_completions::tools_from_definitions(&sample_definitions());

    let body = ee_chat_completions::request_body(
        &profile.model,
        &messages,
        &tools,
        ee_chat_completions::RequestBodyOptions {
            extensions: profile.extensions.as_ref(),
            ..ee_chat_completions::RequestBodyOptions::default()
        },
    );

    assert_eq!(body["model"], "test/model");
    assert_eq!(body["stream"], false);
    assert_eq!(body["tool_choice"], "auto");
    assert_eq!(body["reasoning"]["effort"], "medium");
    assert_eq!(body["tools"][0]["function"]["name"], "read_file");
    assert_eq!(body["messages"][0]["content"], "system");
    assert_eq!(body["messages"][4]["role"], "tool");
}

#[tokio::test]
async fn adapter_sends_profile_system_prompt_and_normalized_tools() {
    let scripted = ScriptedCompletion::new(vec![response_with_text("done")]);
    let adapter =
        OpenRouterModelAdapter::with_completion(test_config(), scripted_client(scripted.clone()));
    let (_cancel_tx, cancel) = tokio::sync::watch::channel(false);

    let response = adapter.complete(sample_request(), cancel).await.expect("completes");

    assert_eq!(response.text, "done");
    let bodies = scripted.request_bodies();
    assert_eq!(bodies[0]["messages"][0]["role"], "system");
    assert_eq!(bodies[0]["messages"][0]["content"], "system");
    assert_eq!(bodies[0]["messages"][4]["role"], "tool");
    assert_eq!(bodies[0]["tools"][0]["function"]["name"], "read_file");
}

#[tokio::test]
async fn adapter_maps_tool_calls_reasoning_and_usage_onto_the_normalized_response() {
    let scripted = ScriptedCompletion::new(vec![json!({
        "choices": [{
            "message": {
                "content": "done",
                "reasoning": "think first",
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": { "name": "read_file", "arguments": "{\"path\":\"/tmp/x\"}" }
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": { "prompt_tokens": 10, "completion_tokens": 4 }
    })]);
    let adapter = OpenRouterModelAdapter::with_completion(test_config(), scripted_client(scripted));
    let (_cancel_tx, cancel) = tokio::sync::watch::channel(false);

    let response = adapter.complete(sample_request(), cancel).await.expect("completes");

    assert_eq!(response.text, "done");
    assert_eq!(response.reasoning.as_deref(), Some("think first"));
    assert_eq!(response.tool_intents.len(), 1);
    assert_eq!(response.tool_intents[0].tool_call_id, "call_1");
    assert_eq!(response.tool_intents[0].name, "read_file");
    assert_eq!(response.tool_intents[0].arguments["path"], "/tmp/x");
    assert!(!response.completed, "tool calls continue the turn");
    assert_eq!(response.usage.input_tokens, Some(10));
    assert_eq!(response.usage.output_tokens, Some(4));
}

#[tokio::test]
async fn adapter_missing_key_fails_before_any_model_call() {
    let mut config = test_config();
    config.api_key = None;
    let scripted = ScriptedCompletion::new(vec![response_with_text("done")]);
    let adapter =
        OpenRouterModelAdapter::with_completion(config, scripted_client(scripted.clone()));
    let (_cancel_tx, cancel) = tokio::sync::watch::channel(false);

    let error = adapter.complete(sample_request(), cancel).await.expect_err("no key");

    assert!(error.to_string().contains("OPENROUTER_API_KEY is not set"), "{error}");
    assert!(scripted.request_bodies().is_empty(), "no request may be attempted");
}

// ── Orchestrated mode over the framework server ──────────────────────

type ScriptedCompletion = test_support::ScriptedOpenRouterCompletion;

fn scripted_client(script: ScriptedCompletion) -> Arc<CompletionClient> {
    script.client()
}

fn never_client(script: ScriptedCompletion) -> Arc<CompletionClient> {
    script.client()
}

fn response_with_tool_args(id: &str, name: &str, arguments: Value) -> Value {
    json!({
        "choices": [{
            "message": {
                "content": null,
                "tool_calls": [{
                    "id": id,
                    "type": "function",
                    "function": { "name": name, "arguments": arguments.to_string() }
                }]
            },
            "finish_reason": "tool_calls"
        }]
    })
}

fn response_with_tool_call(id: &str, name: &str, path: &str) -> Value {
    response_with_tool_args(id, name, json!({ "path": path }))
}

fn response_with_text(text: &str) -> Value {
    json!({
        "choices": [{ "message": { "content": text }, "finish_reason": "stop" }]
    })
}

fn response_with_handoff(summary: &str) -> Value {
    response_with_text(
        &json!({
            "schema_version": 1,
            "summary": summary,
            "findings": [],
            "citations": { "files": [], "tools": [] },
            "unresolved": [],
            "recommended_actions": [],
        })
        .to_string(),
    )
}

fn response_with_reasoning(reasoning: &str, text: &str) -> Value {
    json!({
        "choices": [{
            "message": { "reasoning": reasoning, "content": text },
            "finish_reason": "stop"
        }]
    })
}

// Minimal server harness over the framework's memory transport.
struct Harness {
    handle: ee_agent_acp_server::MemoryTransportHandle,
    pending: Arc<Mutex<VecDeque<ee_agent_acp_server::JsonRpcFrame>>>,
}

impl Harness {
    fn send(&self, frame: RawJsonRpcMessage) -> bool {
        self.handle.send(ee_agent_acp_server::JsonRpcFrame::Single(frame))
    }

    async fn next_frames(&self, count: usize) -> Vec<RawJsonRpcMessage> {
        for _ in 0..5_000 {
            let frames = {
                let mut pending = self.pending.lock().expect("harness pending poisoned");
                if pending.len() < count {
                    pending.extend(self.handle.take_outbound());
                }
                // Drain only a full batch: returning a partial one makes callers
                // that index `frames[count - 1]` panic when the responder is slow.
                // Partial frames stay queued for the next attempt.
                if pending.len() < count {
                    Vec::new()
                } else {
                    let mut collected = Vec::with_capacity(count);
                    while collected.len() < count {
                        match pending.pop_front() {
                            Some(ee_agent_acp_server::JsonRpcFrame::Single(message)) => {
                                collected.push(message)
                            }
                            Some(batch) => {
                                panic!(
                                    "a batch response is queued; use a batch-aware harness instead: {batch:?}"
                                )
                            }
                            None => break,
                        }
                    }
                    collected
                }
            };
            if !frames.is_empty() {
                return frames;
            }
            tokio::task::yield_now().await;
        }
        panic!("timed out waiting for {count} outbound frames");
    }

    async fn shutdown(
        self,
        task: tokio::task::JoinHandle<Result<(), ee_agent_acp_server::AcpServerError>>,
    ) {
        drop(self.handle);
        task.await.expect("server task joins").expect("server exits cleanly on EOF");
    }
}

fn request(id: i64, method: &str, params: Value) -> RawJsonRpcMessage {
    RawJsonRpcMessage::request(method.to_string(), params, RequestId::Number(id))
        .expect("test request builds")
}

fn notification(method: &str, params: Value) -> RawJsonRpcMessage {
    RawJsonRpcMessage::notification(method.to_string(), params).expect("test notification builds")
}

fn request_result(frame: RawJsonRpcMessage) -> Value {
    let Response::Result { result, .. } = unwrap_response(frame) else {
        panic!("expected a result response");
    };
    result
}

fn request_error(frame: RawJsonRpcMessage) -> RpcError {
    let Response::Error { error, .. } = unwrap_response(frame) else {
        panic!("expected an error response");
    };
    error
}

fn unwrap_response(frame: RawJsonRpcMessage) -> Response<Value> {
    let RawJsonRpcMessage::Response(response) = frame else {
        panic!("expected a response frame, got {frame:?}");
    };
    response
}

fn raw_params_to_value(params: Option<ee_agent_protocol::RawJsonRpcParams>) -> Value {
    match params {
        None => Value::Null,
        Some(ee_agent_protocol::RawJsonRpcParams::Object(map)) => Value::Object(map),
        Some(ee_agent_protocol::RawJsonRpcParams::Array(array)) => Value::Array(array),
    }
}

fn spawn_server(
    adapter: OpenRouterModelAdapter,
    config: OrchestratorConfig,
) -> (Harness, tokio::task::JoinHandle<Result<(), ee_agent_acp_server::AcpServerError>>) {
    let provider_config = OrchestratorProviderConfig {
        implementation: ee_agent_protocol::Implementation::new(
            "ee-agent-openrouter",
            env!("CARGO_PKG_VERSION"),
        )
        .title("OpenRouter"),
        orchestrator: config,
        ..OrchestratorProviderConfig::default()
    };
    let provider = OrchestratorProvider::with_policy(
        provider_config,
        Arc::new(adapter),
        openrouter_orchestrated_policy(),
    );
    let server = ee_agent_acp_server::AcpAgentServer::new(
        provider,
        ee_agent_acp_server::AcpAgentServerConfig::default(),
    );
    let (transport, handle) = ee_agent_acp_server::MemoryTransport::new();
    let task = tokio::spawn(async move { server.run_with_transport(transport).await });
    (Harness { handle, pending: Arc::new(Mutex::new(VecDeque::new())) }, task)
}

async fn new_session(handle: &Harness, id: i64) -> String {
    handle.send(request(
        id,
        "session/new",
        json!({
            "cwd": "/work",
            "additionalDirectories": [],
            "mcpServers": [],
        }),
    ));
    let result = request_result(handle.next_frames(1).await.remove(0));
    let session_id = result["sessionId"].as_str().expect("session id").to_string();
    // The provider advertises its initial slash commands after the
    // session/new response; drain the update before the prompt flows.
    let frame = handle.next_frames(1).await.remove(0);
    let RawJsonRpcMessage::Notification(update) = &frame else {
        panic!("expected the available_commands_update, got {frame:?}");
    };
    assert_eq!(
        raw_params_to_value(update.params.clone())["update"]["sessionUpdate"],
        "available_commands_update"
    );
    session_id
}

async fn new_session_with_mcp(handle: &Harness, id: i64, mcp_servers: Value) -> String {
    handle.send(request(
        id,
        "session/new",
        json!({
            "cwd": "/work",
            "additionalDirectories": [],
            "mcpServers": mcp_servers,
        }),
    ));
    let result = request_result(handle.next_frames(1).await.remove(0));
    let session_id = result["sessionId"].as_str().expect("session id").to_string();
    // Same advertisement drain as `new_session`.
    let frame = handle.next_frames(1).await.remove(0);
    let RawJsonRpcMessage::Notification(update) = &frame else {
        panic!("expected the available_commands_update, got {frame:?}");
    };
    assert_eq!(
        raw_params_to_value(update.params.clone())["update"]["sessionUpdate"],
        "available_commands_update"
    );
    session_id
}

fn prompt_params(session_id: &str, text: &str) -> Value {
    json!({
        "sessionId": session_id,
        "prompt": [{ "type": "text", "text": text }],
    })
}

async fn set_write_mode(handle: &Harness, session_id: &str, request_id: i64) {
    handle.send(request(
        request_id,
        "session/set_mode",
        json!({ "sessionId": session_id, "modeId": "write" }),
    ));
    assert_eq!(request_result(handle.next_frames(1).await.remove(0)), json!({}));
}

/// Drains the MCP diagnostics thought updates emitted at prompt start
/// (Phase 12) until the summary `mcp-diagnostics` message is seen.
/// Every frame here is a thought chunk (diagnostics precede the plan
/// update), so no push-back is needed.
async fn drain_mcp_diagnostics(handle: &Harness) {
    loop {
        let frame = handle.next_frames(1).await.remove(0);
        let RawJsonRpcMessage::Notification(update) = &frame else {
            panic!("expected an update while draining, got {frame:?}");
        };
        let params = raw_params_to_value(update.params.clone());
        assert_eq!(
            params["update"]["sessionUpdate"], "agent_thought_chunk",
            "only thought updates precede the plan"
        );
        if params["update"]["messageId"] == "mcp-diagnostics" {
            return;
        }
    }
}

#[tokio::test]
async fn orchestrated_mode_starts_through_acp_agent_server_without_network() {
    let script = ScriptedCompletion::new(vec![response_with_text("unused")]);
    let adapter = OpenRouterModelAdapter::with_completion(test_config(), scripted_client(script));
    let (handle, task) = spawn_server(adapter, OrchestratorConfig::default());

    handle.send(request(1, "initialize", json!({ "protocolVersion": 1 })));

    let result = request_result(handle.next_frames(1).await.remove(0));
    assert_eq!(result["protocolVersion"], 1);
    assert_eq!(result["agentInfo"]["name"], "ee-agent-openrouter");
    assert_eq!(result["agentInfo"]["title"], "OpenRouter");

    handle.shutdown(task).await;
}

#[tokio::test]
async fn orchestrated_mode_streams_reasoning_and_final_answer_updates() {
    let script = ScriptedCompletion::new(vec![response_with_reasoning("plan step", "final")]);
    let adapter = OpenRouterModelAdapter::with_completion(test_config(), scripted_client(script));
    let (handle, task) = spawn_server(adapter, OrchestratorConfig::default());
    let session_id = new_session(&handle, 1).await;

    handle.send(request(2, "session/prompt", prompt_params(&session_id, "hello")));

    drain_mcp_diagnostics(&handle).await;
    let frames = handle.next_frames(5).await;
    let thought_params = raw_params_to_value(match &frames[1] {
        RawJsonRpcMessage::Notification(update) => update.params.clone(),
        other => panic!("expected thought update, got {other:?}"),
    });
    assert_eq!(thought_params["update"]["sessionUpdate"], "agent_thought_chunk");
    assert_eq!(thought_params["update"]["content"]["text"], "plan step");
    let answer_params = raw_params_to_value(match &frames[2] {
        RawJsonRpcMessage::Notification(update) => update.params.clone(),
        other => panic!("expected answer update, got {other:?}"),
    });
    assert_eq!(answer_params["update"]["sessionUpdate"], "agent_message_chunk");
    assert_eq!(answer_params["update"]["content"]["text"], "final");
    let final_params = raw_params_to_value(match &frames[3] {
        RawJsonRpcMessage::Notification(update) => update.params.clone(),
        other => panic!("expected host final response update, got {other:?}"),
    });
    assert_eq!(final_params["update"]["messageId"], "ee-final-response-1");
    assert!(
        final_params["update"]["content"]["text"]
            .as_str()
            .is_some_and(|text| text.contains("completion: unverified"))
    );
    let result = request_result(frames[4].clone());
    assert_eq!(result["stopReason"], "end_turn");

    handle.shutdown(task).await;
}

#[tokio::test]
async fn orchestrated_mode_cancels_pending_model_round_promptly() {
    let script = ScriptedCompletion::never();
    let adapter =
        OpenRouterModelAdapter::with_completion(test_config(), never_client(script.clone()));
    let (handle, task) = spawn_server(adapter, OrchestratorConfig::default());
    let session_id = new_session(&handle, 1).await;

    handle.send(request(2, "session/prompt", prompt_params(&session_id, "wait")));
    drain_mcp_diagnostics(&handle).await;
    let plan = handle.next_frames(1).await.remove(0);
    assert!(matches!(plan, RawJsonRpcMessage::Notification(_)), "plan update first");
    handle.send(notification("session/cancel", json!({ "sessionId": session_id })));

    let result = request_result(handle.next_frames(1).await.remove(0));
    assert_eq!(result["stopReason"], "cancelled");
    assert_eq!(script.bodies().len(), 1, "model request started before cancellation");

    handle.shutdown(task).await;
}

#[tokio::test]
async fn orchestrated_mode_keeps_openrouter_key_out_of_messages_tools_and_events() {
    let secret = "sk-secret-phase-11";
    let mut config = test_config();
    config.api_key = Some(secret.to_string());
    let script =
        ScriptedCompletion::new(vec![response_with_reasoning("safe reasoning", "safe answer")]);
    let adapter = OpenRouterModelAdapter::with_completion(config, scripted_client(script.clone()));
    let (handle, task) = spawn_server(adapter, OrchestratorConfig::default());
    let session_id = new_session(&handle, 1).await;

    handle.send(request(2, "session/prompt", prompt_params(&session_id, "hello")));

    drain_mcp_diagnostics(&handle).await;
    let frames = handle.next_frames(5).await;
    let result = request_result(frames[4].clone());
    assert_eq!(result["stopReason"], "end_turn");
    let bodies = serde_json::to_string(&script.bodies()).expect("bodies serialize");
    let events = frames.iter().map(|frame| format!("{frame:?}")).collect::<String>();

    assert!(!bodies.contains(secret), "API key must not enter model messages or tool schemas");
    assert!(!events.contains(secret), "API key must not enter ACP updates or prompt result");

    handle.shutdown(task).await;
}

#[test]
fn openrouter_orchestrated_policy_admits_editor_writes_without_bypassing_host_gate() {
    use ee_agent_orchestrator::{SideEffectClass, SideEffectSubclass};

    let policy = openrouter_orchestrated_policy();
    let context = ee_agent_orchestrator::PolicyContext::default();
    assert!(
        policy
            .check(
                &ToolDefinition::new("create_terminal", "runs")
                    .side_effect_class(SideEffectClass::Execute),
                context,
            )
            .allow
    );
    assert!(
        policy
            .check(
                &ToolDefinition::new("delegate_task", "delegates")
                    .side_effect_class(SideEffectClass::Delegate),
                context,
            )
            .allow
    );
    assert!(
        policy
            .check(
                &ToolDefinition::new("write_file", "writes")
                    .side_effect_class(SideEffectClass::Write)
                    .side_effect_subclass(SideEffectSubclass::Overwrite),
                context,
            )
            .allow,
        "admission only reaches ACP fs/writeTextFile; BridgeUiHandler still requires approval"
    );
    assert!(
        !policy
            .check(
                &ToolDefinition::new("delete_file", "deletes")
                    .side_effect_class(SideEffectClass::Write)
                    .side_effect_subclass(SideEffectSubclass::Delete),
                context,
            )
            .allow,
        "unrelated destructive writes remain denied before any host request"
    );
}

#[tokio::test]
async fn orchestrated_mode_executes_read_file_through_client_bridge() {
    let script = ScriptedCompletion::new(vec![
        response_with_tool_call("call_1", "tool_read_file", "/tmp/notes.txt"),
        response_with_text("done"),
    ]);
    let adapter =
        OpenRouterModelAdapter::with_completion(test_config(), scripted_client(script.clone()));
    let (handle, task) = spawn_server(adapter, OrchestratorConfig::default());
    let session_id = new_session(&handle, 1).await;

    handle.send(request(2, "session/prompt", prompt_params(&session_id, "read a file")));
    drain_mcp_diagnostics(&handle).await;
    // plan, pending tool-call, in-progress tool-call, then the
    // framework-owned fs request.
    let frames = handle.next_frames(4).await;
    let RawJsonRpcMessage::Request(fs_request) = &frames[3] else {
        panic!("fourth frame is the fs request, got {:?}", frames[3]);
    };
    assert_eq!(fs_request.method.as_ref(), "fs/read_text_file");
    let fs_params = raw_params_to_value(fs_request.params.clone());
    assert_eq!(fs_params["sessionId"], session_id);
    assert_eq!(fs_params["path"], "/tmp/notes.txt");

    // Answer the bridge call; the tool observation lands in the next
    // model request, then the answer and evidence-gated final report
    // stream before the unchanged ACP response.
    handle.send(RawJsonRpcMessage::response(
        fs_request.id.clone(),
        Ok(json!({ "content": "file contents" })),
    ));
    let frames = handle.next_frames(4).await;
    let completed_update = raw_params_to_value(match &frames[0] {
        RawJsonRpcMessage::Notification(update) => update.params.clone(),
        other => panic!("expected completed tool-call update, got {other:?}"),
    });
    assert_eq!(completed_update["update"]["sessionUpdate"], "tool_call_update");
    assert_eq!(completed_update["update"]["status"], "completed");

    let message_params = raw_params_to_value(match &frames[1] {
        RawJsonRpcMessage::Notification(update) => update.params.clone(),
        other => panic!("expected message update, got {other:?}"),
    });
    assert_eq!(message_params["update"]["sessionUpdate"], "agent_message_chunk");
    assert!(message_params.to_string().contains("done"));
    let final_params = raw_params_to_value(match &frames[2] {
        RawJsonRpcMessage::Notification(update) => update.params.clone(),
        other => panic!("expected host final response update, got {other:?}"),
    });
    assert_eq!(final_params["update"]["messageId"], "ee-final-response-1");

    let result = request_result(frames[3].clone());
    assert_eq!(result["stopReason"], "end_turn");

    // The second model round carried the tool observation.
    let bodies = script.bodies();
    assert_eq!(bodies.len(), 2);
    let second = &bodies[1]["messages"];
    let tool_message = second
        .as_array()
        .expect("messages array")
        .iter()
        .find(|message| message["role"] == "tool")
        .expect("tool observation appended");
    assert_eq!(tool_message["tool_call_id"], "call_1");
    assert!(tool_message["content"].as_str().unwrap_or_default().contains("file contents"));

    handle.shutdown(task).await;
}

#[tokio::test]
async fn orchestrated_mode_executes_terminal_create_through_client_bridge() {
    let script = ScriptedCompletion::new(vec![
        response_with_tool_args("call_1", "create_terminal", json!({ "command": "echo hi" })),
        response_with_text("done"),
    ]);
    let adapter =
        OpenRouterModelAdapter::with_completion(test_config(), scripted_client(script.clone()));
    let (handle, task) = spawn_server(adapter, OrchestratorConfig::default());
    let session_id = new_session(&handle, 1).await;
    set_write_mode(&handle, &session_id, 2).await;

    handle.send(request(3, "session/prompt", prompt_params(&session_id, "run echo")));
    drain_mcp_diagnostics(&handle).await;
    let frames = handle.next_frames(4).await;
    let RawJsonRpcMessage::Request(terminal_request) = &frames[3] else {
        panic!("fourth frame is terminal/create, got {:?}", frames[3]);
    };
    assert_eq!(terminal_request.method.as_ref(), "terminal/create");
    let terminal_params = raw_params_to_value(terminal_request.params.clone());
    assert_eq!(terminal_params["sessionId"], session_id);
    assert_eq!(terminal_params["command"], "echo hi");

    handle.send(RawJsonRpcMessage::response(
        terminal_request.id.clone(),
        Ok(json!({ "terminalId": "term-1" })),
    ));
    // The completed update is followed by the between-step background poll.
    let frames = handle.next_frames(2).await;
    let completed_update = raw_params_to_value(match &frames[0] {
        RawJsonRpcMessage::Notification(update) => update.params.clone(),
        other => panic!("expected completed tool-call update, got {other:?}"),
    });
    assert_eq!(completed_update["update"]["status"], "completed");
    let RawJsonRpcMessage::Request(poll) = &frames[1] else {
        panic!("second frame is the background terminal poll, got {:?}", frames[1]);
    };
    assert_eq!(poll.method.as_ref(), "terminal/output");
    handle.send(RawJsonRpcMessage::response(
        poll.id.clone(),
        Ok(json!({
            "output": "hi",
            "truncated": false,
            "exitStatus": { "exitCode": 0 },
        })),
    ));
    let frames = handle.next_frames(2).await;
    assert!(
        matches!(&frames[0], RawJsonRpcMessage::Notification(_)),
        "first frame after the poll is streamed output: {:?}",
        frames[0]
    );
    let mut stop_reason = None;
    for _ in 0..12 {
        let frame = handle.next_frames(1).await.remove(0);
        if let RawJsonRpcMessage::Response(response) = frame {
            let Response::Result { result, .. } = response else {
                panic!("expected a result response");
            };
            stop_reason = Some(result["stopReason"].clone());
            break;
        }
    }
    assert_eq!(stop_reason.expect("turn completed"), "end_turn");

    handle.shutdown(task).await;
}

#[tokio::test]
async fn orchestrated_mode_executes_delegate_task_in_write_mode() {
    let script = ScriptedCompletion::new(vec![
        response_with_tool_args(
            "call_1",
            "delegate_task",
            json!({ "prompt": "inspect", "role_name": "summarizer" }),
        ),
        response_with_handoff("child answer"),
        response_with_text("parent done"),
    ]);
    let adapter =
        OpenRouterModelAdapter::with_completion(test_config(), scripted_client(script.clone()));
    let (handle, task) = spawn_server(adapter, OrchestratorConfig::default());
    let session_id = new_session(&handle, 1).await;
    set_write_mode(&handle, &session_id, 2).await;

    handle.send(request(3, "session/prompt", prompt_params(&session_id, "delegate")));
    drain_mcp_diagnostics(&handle).await;
    let frames = handle.next_frames(7).await;
    let completed_update = raw_params_to_value(match &frames[3] {
        RawJsonRpcMessage::Notification(update) => update.params.clone(),
        other => panic!("expected completed delegate update, got {other:?}"),
    });
    assert_eq!(completed_update["update"]["sessionUpdate"], "tool_call_update");
    assert_eq!(completed_update["update"]["status"], "completed");
    assert_eq!(request_result(frames[6].clone())["stopReason"], "end_turn");
    assert_eq!(script.bodies().len(), 3, "parent, child, parent model rounds");

    handle.shutdown(task).await;
}

#[tokio::test]
async fn orchestrated_mode_respects_max_tool_calls_budget() {
    let script = ScriptedCompletion::new(vec![
        response_with_tool_call("call_1", "read_file", "/tmp/a"),
        response_with_tool_call("call_2", "read_file", "/tmp/b"),
    ]);
    let adapter = OpenRouterModelAdapter::with_completion(test_config(), scripted_client(script));
    let config =
        OrchestratorConfig { max_tool_calls_per_turn: Some(1), ..OrchestratorConfig::default() };
    let (handle, task) = spawn_server(adapter, config);
    let session_id = new_session(&handle, 1).await;

    handle.send(request(2, "session/prompt", prompt_params(&session_id, "read files")));
    drain_mcp_diagnostics(&handle).await;
    // plan, pending, in-progress, fs request for the first tool call.
    let frames = handle.next_frames(4).await;
    let RawJsonRpcMessage::Request(fs_request) = &frames[3] else {
        panic!("expected the fs request, got {:?}", frames[3]);
    };
    handle.send(RawJsonRpcMessage::response(fs_request.id.clone(), Ok(json!({ "content": "a" }))));
    // Completed update, then the loop stops on the budget denial.
    let frames = handle.next_frames(2).await;
    let completed_update = raw_params_to_value(match &frames[0] {
        RawJsonRpcMessage::Notification(update) => update.params.clone(),
        other => panic!("expected completed update, got {other:?}"),
    });
    assert_eq!(completed_update["update"]["sessionUpdate"], "tool_call_update");
    let error = request_error(frames[1].clone());
    assert!(
        error.message.contains("budget exceeded"),
        "second tool call denied by budget: {}",
        error.message
    );

    handle.shutdown(task).await;
}

// ── Phase 12: ee MCP proxy through orchestrated OpenRouter ───────────

mod mcp;
