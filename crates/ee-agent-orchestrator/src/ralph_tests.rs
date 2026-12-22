//! Unit and integration tests for the outer fresh-context Ralph loop.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ee_agent_acp_server::{
    AgentProvider, ClientBridge, NewSessionContext, PromptContext, UpdateSink,
};
use ee_agent_protocol::{ContentBlock, SessionId, StopReason, TextContent};
use serde_json::json;
use tokio::sync::{mpsc, watch};

use crate::config::OrchestratorConfig;
use crate::error::OrchestratorError;
use crate::events::OrchestratorEvent;
use crate::memory::{MemoryItem, MemoryStore};
use crate::model::ModelResponse;
use crate::policy::{PolicyEngine, ToolPolicy};
use crate::prompt::PromptBundle;
use crate::provider_adapter::{OrchestratorProvider, OrchestratorProviderConfig};
use crate::ralph::{
    DEFAULT_RALPH_MAX_ITERATIONS, DEFAULT_RALPH_MAX_STALLED, RalphConfig, RalphRunRequest,
    RalphStopReason, RalphVerifier, VerifyFuture, VerifyOutcome, WorkspaceCommandVerifier,
    parse_ralph_args, run_ralph_loop,
};
use crate::runtime::{OrchestratorRuntime, StrategicRecoveryContext};
use crate::stop_gate::StopGateConfig;
use crate::strategy::StrategicInput;
use crate::tasks::TaskGraph;
use crate::test_support::{FakeModel, FakeTool};
use crate::tools::{SideEffectClass, ToolDefinition, ToolIntent, ToolResult};

#[derive(Clone)]
struct ScriptedVerifier {
    outcomes: Arc<Mutex<VecDeque<VerifyOutcome>>>,
    commands: Arc<Mutex<Vec<String>>>,
}

impl ScriptedVerifier {
    fn new(outcomes: Vec<VerifyOutcome>) -> Self {
        Self {
            outcomes: Arc::new(Mutex::new(outcomes.into())),
            commands: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn commands(&self) -> Vec<String> {
        self.commands.lock().expect("verifier commands poisoned").clone()
    }
}

impl RalphVerifier for ScriptedVerifier {
    fn verify<'a>(&'a self, command: &'a str, _cancel: watch::Receiver<bool>) -> VerifyFuture<'a> {
        self.commands.lock().expect("verifier commands poisoned").push(command.to_string());
        let outcome =
            self.outcomes.lock().expect("verifier outcomes poisoned").pop_front().unwrap_or(
                VerifyOutcome {
                    passed: false,
                    exit_code: Some(1),
                    summary: "scripted verifier exhausted".to_string(),
                },
            );
        Box::pin(async move { Ok(outcome) })
    }
}

fn plumbing()
-> (UpdateSink, ClientBridge, mpsc::UnboundedReceiver<ee_agent_acp_server::server::OutboundEvent>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        UpdateSink::new_for_test(SessionId::new("s-ralph"), tx.clone()),
        ClientBridge::new_for_test(Duration::from_secs(5), tx),
        rx,
    )
}

fn ralph_runtime(model: Arc<FakeModel>, stop_gate_enabled: bool) -> Arc<OrchestratorRuntime> {
    let mut memory = MemoryStore::new(4_096);
    memory.insert(MemoryItem::new("decision:arch", "keep parser pure")).expect("inserts");
    let config = OrchestratorConfig {
        stop_gate: StopGateConfig { enabled: stop_gate_enabled, max_repairs: 0 },
        ..OrchestratorConfig::default()
    };
    let policy = PolicyEngine::new(ToolPolicy {
        allow_read: true,
        allow_write: true,
        allow_execute: true,
        ..ToolPolicy::default()
    });
    let runtime = OrchestratorRuntime::with_state(config, model, policy, TaskGraph::new(), memory)
        .into_shared();
    runtime
        .register_tool(Arc::new(FakeTool::new(
            ToolDefinition::new("write_file", "writes a file")
                .side_effect_class(SideEffectClass::Write),
            ToolResult::success("written"),
        )))
        .expect("registers write_file");
    runtime
        .register_tool(Arc::new(FakeTool::new(
            ToolDefinition::new("cargo_check", "runs cargo check")
                .side_effect_class(SideEffectClass::Execute),
            ToolResult::success("check passed"),
        )))
        .expect("registers cargo_check");
    runtime
}

fn recovery_context() -> StrategicRecoveryContext {
    StrategicRecoveryContext::new(
        StrategicInput::default(),
        PromptBundle::default(),
        "test-provider",
    )
}

#[test]
fn parse_ralph_args_handles_defaults_quotes_and_separator() {
    let simple = parse_ralph_args(Some("fix all clippy warnings")).expect("parses simple goal");
    assert_eq!(simple.goal, "fix all clippy warnings");
    assert_eq!(simple.max_iterations, DEFAULT_RALPH_MAX_ITERATIONS);
    assert_eq!(simple.max_stalled, DEFAULT_RALPH_MAX_STALLED);
    assert_eq!(simple.verify_command, None);
    assert_eq!(simple.promise, None);

    let full = parse_ralph_args(Some(
        "max=8 stalled=3 verify=\"cargo test --quiet\" promise=DONE refactor parser",
    ))
    .expect("parses full options");
    assert_eq!(full.max_iterations, 8);
    assert_eq!(full.max_stalled, 3);
    assert_eq!(full.verify_command.as_deref(), Some("cargo test --quiet"));
    assert_eq!(full.promise.as_deref(), Some("DONE"));
    assert_eq!(full.goal, "refactor parser");

    let single_quoted = parse_ralph_args(Some("verify='cargo check -p foo' -- max=1 goal text"))
        .expect("parses single quotes and -- separator");
    assert_eq!(single_quoted.verify_command.as_deref(), Some("cargo check -p foo"));
    assert_eq!(single_quoted.goal, "max=1 goal text");

    let env_goal = parse_ralph_args(Some("RUST_BACKTRACE=1 fix test")).expect("env prefix ok");
    assert_eq!(env_goal.goal, "RUST_BACKTRACE=1 fix test");
}

#[test]
fn parse_ralph_args_rejects_invalid_inputs() {
    assert!(parse_ralph_args(None).is_err());
    assert!(parse_ralph_args(Some("   ")).is_err());
    assert!(parse_ralph_args(Some("max=0 fix")).is_err());
    assert!(parse_ralph_args(Some("max=51 fix")).is_err());
    assert!(parse_ralph_args(Some("stalled=0 fix")).is_err());
    assert!(parse_ralph_args(Some("verify=\"\" fix")).is_err());
    assert!(parse_ralph_args(Some("verify=\"unterminated fix")).is_err());
    assert!(parse_ralph_args(Some("promise=BAD!TOKEN fix")).is_err());
    assert!(parse_ralph_args(Some("max=3")).is_err());
}

#[tokio::test]
async fn ralph_loop_converges_across_fresh_contexts_with_handoff_and_protected_memory() {
    let write_iter1 = ToolIntent::new("tc-1", "write_file", json!({ "path": "/work/a.rs" }));
    let write_iter2 = ToolIntent::new("tc-2", "write_file", json!({ "path": "/work/b.rs" }));
    let model = Arc::new(FakeModel::new(vec![
        // Iteration 1: edits a.rs, emits unique sentinel that must NOT leak into iter 2 transcript.
        ModelResponse::new().tool_intents(vec![write_iter1]),
        ModelResponse::new().text("ITER1_TRANSCRIPT_SENTINEL_ONLY").completed(),
        // Iteration 2: edits b.rs, finishes; verifier passes.
        ModelResponse::new().tool_intents(vec![write_iter2]),
        ModelResponse::new().text("fixed remaining failure").completed(),
    ]));
    let runtime = ralph_runtime(model.clone(), false);
    let verifier = Arc::new(ScriptedVerifier::new(vec![
        VerifyOutcome {
            passed: false,
            exit_code: Some(101),
            summary: "test parser::edge_case FAILED".to_string(),
        },
        VerifyOutcome { passed: true, exit_code: Some(0), summary: "ok. 42 passed".to_string() },
    ]));

    let mut config = RalphConfig::new("fix parser edge case");
    config.max_iterations = 4;
    config.verify_command = Some("cargo test --quiet".to_string());

    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let outcome = run_ralph_loop(
        &runtime,
        RalphRunRequest {
            session_id: SessionId::new("s-ralph"),
            config,
            sink,
            client,
            cancel: cancel_rx,
            recovery_context: recovery_context(),
            verifier: Some(verifier.clone()),
        },
    )
    .await
    .expect("ralph loop succeeds");

    assert_eq!(outcome.stop_reason, RalphStopReason::Verified);
    assert_eq!(outcome.into_prompt_result().stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.iterations.len(), 2);
    assert!(!outcome.iterations[0].verified);
    assert!(outcome.iterations[1].verified);
    assert_eq!(verifier.commands(), vec!["cargo test --quiet", "cargo test --quiet"]);

    let requests = model.requests();
    assert_eq!(requests.len(), 4, "2 calls per iteration");
    let iter2_first_json =
        serde_json::to_string(&requests[2].transcript).expect("serializes iter 2 request");
    assert!(
        !iter2_first_json.contains("ITER1_TRANSCRIPT_SENTINEL_ONLY"),
        "iteration 2 must start with fresh transcript without iter 1 assistant prose: {iter2_first_json}"
    );
    assert!(
        iter2_first_json.contains("test parser::edge_case FAILED"),
        "iteration 2 must receive previous verifier failure handoff: {iter2_first_json}"
    );
    assert!(
        iter2_first_json.contains("/work/a.rs"),
        "iteration 2 must receive previously modified file summary: {iter2_first_json}"
    );
    assert!(
        iter2_first_json.contains("keep parser pure"),
        "protected session memory must survive fresh outer iterations: {iter2_first_json}"
    );

    let events = runtime.event_snapshot();
    assert!(events.iter().any(|event| matches!(
        event,
        OrchestratorEvent::RalphStopped { iterations: 2, reason, .. } if reason == "verified"
    )));
}

#[tokio::test]
async fn ralph_loop_never_accepts_promise_when_verifier_fails() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().text("All done <promise>SHIP</promise>").completed(),
        ModelResponse::new().text("Really done <promise>SHIP</promise>").completed(),
    ]));
    let runtime = ralph_runtime(model.clone(), false);
    let verifier = Arc::new(ScriptedVerifier::new(vec![
        VerifyOutcome { passed: false, exit_code: Some(1), summary: "lint failed".to_string() },
        VerifyOutcome { passed: true, exit_code: Some(0), summary: "lint clean".to_string() },
    ]));

    let mut config = RalphConfig::new("clean lint");
    config.max_iterations = 3;
    config.verify_command = Some("cargo clippy".to_string());
    config.promise = Some("SHIP".to_string());

    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let outcome = run_ralph_loop(
        &runtime,
        RalphRunRequest {
            session_id: SessionId::new("s-ralph"),
            config,
            sink,
            client,
            cancel: cancel_rx,
            recovery_context: recovery_context(),
            verifier: Some(verifier),
        },
    )
    .await
    .expect("ralph loop succeeds");

    assert_eq!(outcome.stop_reason, RalphStopReason::Verified);
    assert_eq!(outcome.iterations.len(), 2, "failing verifier must block promise-only stop");
    assert!(outcome.iterations[0].promise_matched);
    assert!(!outcome.iterations[0].verified);
    assert!(outcome.iterations[1].verified);
}

#[tokio::test]
async fn ralph_loop_stops_early_when_stalled_on_identical_failure() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().text("attempt 1").completed(),
        ModelResponse::new().text("attempt 2").completed(),
        ModelResponse::new().text("attempt 3").completed(),
        ModelResponse::new().text("attempt 4 should never run").completed(),
    ]));
    let runtime = ralph_runtime(model.clone(), false);
    let verifier = Arc::new(ScriptedVerifier::new(vec![
        VerifyOutcome { passed: false, exit_code: Some(1), summary: "same error".to_string() },
        VerifyOutcome { passed: false, exit_code: Some(1), summary: "same error".to_string() },
        VerifyOutcome { passed: false, exit_code: Some(1), summary: "same error".to_string() },
    ]));

    let mut config = RalphConfig::new("fix stuck test");
    config.max_iterations = 5;
    config.max_stalled = 2;
    config.verify_command = Some("cargo test".to_string());

    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let outcome = run_ralph_loop(
        &runtime,
        RalphRunRequest {
            session_id: SessionId::new("s-ralph"),
            config,
            sink,
            client,
            cancel: cancel_rx,
            recovery_context: recovery_context(),
            verifier: Some(verifier),
        },
    )
    .await
    .expect("ralph loop completes cleanly");

    assert_eq!(outcome.stop_reason, RalphStopReason::Stalled);
    assert_eq!(outcome.into_prompt_result().stop_reason, StopReason::Refusal);
    assert_eq!(outcome.iterations.len(), 3, "initial failure + 2 stalled retries");
    assert_eq!(model.requests().len(), 3);
}

#[tokio::test]
async fn ralph_loop_respects_max_iterations_when_failures_keep_changing() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().tool_intents(vec![ToolIntent::new(
            "tc-1",
            "write_file",
            json!({ "path": "/w/1.rs" }),
        )]),
        ModelResponse::new().text("step 1").completed(),
        ModelResponse::new().tool_intents(vec![ToolIntent::new(
            "tc-2",
            "write_file",
            json!({ "path": "/w/2.rs" }),
        )]),
        ModelResponse::new().text("step 2").completed(),
    ]));
    let runtime = ralph_runtime(model.clone(), false);
    let verifier = Arc::new(ScriptedVerifier::new(vec![
        VerifyOutcome { passed: false, exit_code: Some(1), summary: "error A".to_string() },
        VerifyOutcome { passed: false, exit_code: Some(1), summary: "error B".to_string() },
    ]));

    let mut config = RalphConfig::new("big refactor");
    config.max_iterations = 2;
    config.max_stalled = 2;
    config.verify_command = Some("cargo test".to_string());

    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let outcome = run_ralph_loop(
        &runtime,
        RalphRunRequest {
            session_id: SessionId::new("s-ralph"),
            config,
            sink,
            client,
            cancel: cancel_rx,
            recovery_context: recovery_context(),
            verifier: Some(verifier),
        },
    )
    .await
    .expect("ralph loop hits max iterations cleanly");

    assert_eq!(outcome.stop_reason, RalphStopReason::MaxIterations);
    assert_eq!(outcome.into_prompt_result().stop_reason, StopReason::Refusal);
    assert_eq!(outcome.iterations.len(), 2);
}

#[tokio::test]
async fn ralph_loop_stops_on_cancellation_before_running_model() {
    let model = Arc::new(FakeModel::new(vec![ModelResponse::new().text("unused").completed()]));
    let runtime = ralph_runtime(model.clone(), false);

    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(true);
    let outcome = run_ralph_loop(
        &runtime,
        RalphRunRequest {
            session_id: SessionId::new("s-ralph"),
            config: RalphConfig::new("cancelled goal"),
            sink,
            client,
            cancel: cancel_rx,
            recovery_context: recovery_context(),
            verifier: None,
        },
    )
    .await
    .expect("cancelled cleanly");

    assert_eq!(outcome.stop_reason, RalphStopReason::Cancelled);
    assert_eq!(outcome.into_prompt_result().stop_reason, StopReason::Cancelled);
    assert!(outcome.iterations.is_empty());
    assert_eq!(model.requests().len(), 0);
}

#[tokio::test]
async fn ralph_loop_without_verify_command_retries_after_stop_gate_refusal() {
    let model = Arc::new(FakeModel::new(vec![
        // Iter 1: writes without running check -> StopGate refuses.
        ModelResponse::new().tool_intents(vec![ToolIntent::new(
            "tc-w",
            "write_file",
            json!({ "path": "/w/a.rs" }),
        )]),
        ModelResponse::new().text("done without check").completed(),
        // Iter 2: runs cargo_check -> verified EndTurn.
        ModelResponse::new().tool_intents(vec![ToolIntent::new("tc-c", "cargo_check", json!({}))]),
        ModelResponse::new().text("verified now").completed(),
    ]));
    let runtime = ralph_runtime(model.clone(), true);

    let mut config = RalphConfig::new("edit a.rs and verify");
    config.max_iterations = 3;

    let (sink, client, _rx) = plumbing();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let outcome = run_ralph_loop(
        &runtime,
        RalphRunRequest {
            session_id: SessionId::new("s-ralph"),
            config,
            sink,
            client,
            cancel: cancel_rx,
            recovery_context: recovery_context(),
            verifier: None,
        },
    )
    .await
    .expect("ralph loop succeeds");

    assert_eq!(outcome.stop_reason, RalphStopReason::Verified);
    assert_eq!(outcome.iterations.len(), 2);
    assert_eq!(outcome.iterations[0].stop_reason, StopReason::Refusal);
    assert_eq!(outcome.iterations[1].stop_reason, StopReason::EndTurn);
}

#[tokio::test]
async fn workspace_command_verifier_fails_closed_under_read_only_policy() {
    let policy = PolicyEngine::new(ToolPolicy { allow_execute: false, ..ToolPolicy::default() })
        .with_read_only_mode(true);
    let verifier =
        WorkspaceCommandVerifier::new(std::env::temp_dir(), Duration::from_secs(5), policy);
    let (_tx, cancel_rx) = watch::channel(false);
    let error = verifier
        .verify("echo should-not-run", cancel_rx)
        .await
        .expect_err("read-only policy must deny verify command");
    assert!(matches!(error, OrchestratorError::PolicyDenied(_)), "{error:?}");
}

#[tokio::test]
async fn provider_slash_ralph_runs_end_to_end_and_emits_summary() {
    let model = Arc::new(FakeModel::new(vec![
        ModelResponse::new().text("working on it").completed(),
        ModelResponse::new().text("finished <promise>OK</promise>").completed(),
    ]));
    let provider = OrchestratorProvider::with_policy(
        OrchestratorProviderConfig::default(),
        model.clone(),
        PolicyEngine::default(),
    );
    let temp = tempfile::tempdir().expect("tempdir");
    let init = provider
        .new_session(NewSessionContext::new(temp.path().to_path_buf()))
        .await
        .expect("session created");
    assert!(
        init.commands.iter().any(|cmd| cmd.name == ee_agent_protocol::RALPH_COMMAND_NAME),
        "/ralph must be advertised on new sessions"
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    let sink = UpdateSink::new_for_test(init.session_id.clone(), tx.clone());
    let client = ClientBridge::new_for_test(Duration::from_secs(5), tx);
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let result = provider
        .prompt(
            PromptContext::new(
                init.session_id,
                vec![ContentBlock::Text(TextContent::new(
                    "/ralph max=3 promise=OK complete the task",
                ))],
            ),
            sink,
            client,
            cancel_rx,
        )
        .await
        .expect("/ralph completes");
    assert_eq!(result.stop_reason, StopReason::EndTurn);
    assert_eq!(model.requests().len(), 2, "iter 1 missed promise, iter 2 emitted promise");

    let mut chunks = String::new();
    while let Ok(event) = rx.try_recv() {
        if let ee_agent_acp_server::server::OutboundEvent::Update { update, .. } = event
            && let ee_agent_protocol::SessionUpdate::AgentMessageChunk(chunk) = *update
            && let ContentBlock::Text(text) = chunk.content
        {
            chunks.push_str(&text.text);
        }
    }
    assert!(chunks.contains("`/ralph` stopped: verified after 2/3 iteration(s)"), "{chunks}");
}
