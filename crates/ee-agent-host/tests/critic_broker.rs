#![cfg(feature = "test-utils")]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ee_agent_host::fake::{FakeAgent, FakeAgentScript, FakeAgentTransport, wire};
use ee_agent_host::{
    AgentManager, AgentManagerConfig, ClientRequest, CriticAgentBroker, CriticProgressEvent,
    CriticRevisionObserver, CriticWarmPool, ExternalCriticConfig, ExternalCriticTrust,
    ExternalCriticUnavailable, ExternalCritiqueOutcome, ExternalCritiqueRequest,
    FakeTransportFactory, HandlerCapabilities, ProtocolPreference, RecordingHandler,
};
use ee_agent_orchestrator::{
    CritiqueFinding, CritiqueReport, CritiqueSeverity, CritiqueTarget, FindingConfidence,
    FindingEvidence, ReportEvidence,
};
use serde_json::json;
use tokio::sync::{mpsc, watch};

const TEST_TIMEOUT: Duration = Duration::from_secs(3);

struct FixedRevision;

impl CriticRevisionObserver for FixedRevision {
    fn current_revision(&self, _worktree_roots: &[PathBuf]) -> Result<String, String> {
        Ok(String::from("rev-1"))
    }
}

fn revision_observer() -> Arc<dyn CriticRevisionObserver> {
    Arc::new(FixedRevision)
}

struct AdvancingRevision(AtomicUsize);

impl CriticRevisionObserver for AdvancingRevision {
    fn current_revision(&self, _worktree_roots: &[PathBuf]) -> Result<String, String> {
        let call = self.0.fetch_add(1, Ordering::SeqCst);
        Ok(if call == 0 { String::from("rev-1") } else { String::from("rev-2") })
    }
}

#[derive(Clone)]
struct ScriptedFake {
    script: FakeAgentScript,
    handle: Arc<Mutex<Option<FakeAgent>>>,
}

impl ScriptedFake {
    fn new(script: FakeAgentScript) -> Self {
        Self { script, handle: Arc::new(Mutex::new(None)) }
    }

    fn spawned(&self) -> bool {
        self.handle.lock().expect("fake handle poisoned").is_some()
    }

    async fn agent(&self) -> FakeAgent {
        tokio::time::timeout(TEST_TIMEOUT, async {
            loop {
                if let Some(agent) = self.handle.lock().expect("fake handle poisoned").clone() {
                    break agent;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("fake agent spawned")
    }
}

impl FakeTransportFactory for ScriptedFake {
    fn build(&self) -> FakeAgentTransport {
        let (agent, transport) = FakeAgent::spawn(self.script.clone());
        *self.handle.lock().expect("fake handle poisoned") = Some(agent);
        transport
    }
}

fn root_script() -> FakeAgentScript {
    FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({ "protocolVersion": 1, "agentCapabilities": {} }))
        .wait_for("session/new")
        .respond(json!({ "sessionId": "root-s" }))
        .wait_for("session/prompt")
        .emit(wire::session_update(
            "root-s",
            wire::agent_message_chunk(
                "root-m",
                "Accepted verified critic evidence; plan unchanged.",
            ),
        ))
        .respond(json!({ "stopReason": "end_turn" }))
}

fn critic_script(raw_report: String) -> FakeAgentScript {
    FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({
            "protocolVersion": 1,
            "agentCapabilities": { "sessionCapabilities": { "close": {} } }
        }))
        .wait_for("session/new")
        .respond(json!({ "sessionId": "critic-s" }))
        .wait_for("session/prompt")
        .emit(wire::session_update("critic-s", wire::agent_message_chunk("critic-m", &raw_report)))
        .respond(json!({ "stopReason": "end_turn" }))
        .wait_for("session/close")
        .respond(json!({}))
}

fn critic_script_with_write_attempt(raw_report: String) -> FakeAgentScript {
    FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({
            "protocolVersion": 1,
            "agentCapabilities": { "sessionCapabilities": { "close": {} } }
        }))
        .wait_for("session/new")
        .respond(json!({ "sessionId": "critic-s" }))
        .wait_for("session/prompt")
        .emit(json!({
            "jsonrpc": "2.0",
            "id": 900,
            "method": "fs/write_text_file",
            "params": {
                "sessionId": "critic-s",
                "path": "/work/forbidden.rs",
                "content": "mutated"
            }
        }))
        .wait_for_response(900)
        .emit(wire::session_update("critic-s", wire::agent_message_chunk("critic-m", &raw_report)))
        .respond(json!({ "stopReason": "end_turn" }))
        .wait_for("session/close")
        .respond(json!({}))
}

fn make_manager_with(
    root: &ScriptedFake,
    critic: &ScriptedFake,
    protocol: ProtocolPreference,
) -> (AgentManager, Arc<RecordingHandler>) {
    let mut config = AgentManagerConfig {
        agents: BTreeMap::from([
            ("root".into(), ee_agent_host::AgentProcessConfig::new("root-unused")),
            ("critic".into(), ee_agent_host::AgentProcessConfig::new("critic-unused")),
        ]),
        protocols: BTreeMap::from([(String::from("critic"), protocol)]),
        ee_proxy_enabled: true,
        workspace_memory: Default::default(),
        fake_transports: BTreeMap::new(),
        ..AgentManagerConfig::default()
    };
    config.fake_transports.insert("root".into(), Arc::new(root.clone()));
    config.fake_transports.insert("critic".into(), Arc::new(critic.clone()));
    let handler = Arc::new(RecordingHandler::new(HandlerCapabilities::all()));
    let (events, _rx) = mpsc::unbounded_channel();
    (AgentManager::new(config, handler.clone(), events), handler)
}

fn make_manager(
    root: &ScriptedFake,
    critic: &ScriptedFake,
) -> (AgentManager, Arc<RecordingHandler>) {
    make_manager_with(root, critic, ProtocolPreference::Auto)
}

fn request(automatic: bool) -> ExternalCritiqueRequest {
    ExternalCritiqueRequest {
        root_agent_id: "root".into(),
        target: CritiqueTarget::Implementation,
        untrusted_context: "changed file: src/lib.rs\nvalidation: cargo test passed".into(),
        observed_evidence: ReportEvidence::default(),
        worktree_roots: vec![PathBuf::from("/work"), PathBuf::from("/readonly-extra")],
        automatic,
        revision: "rev-1".into(),
    }
}

fn config(trust: ExternalCriticTrust) -> ExternalCriticConfig {
    ExternalCriticConfig {
        agent_id: "critic".into(),
        trust,
        require_independent_agent: true,
        model_id: None,
        root_model_id: None,
        mcp_servers: Vec::new(),
    }
}

fn same_provider_config(model_id: Option<&str>) -> ExternalCriticConfig {
    ExternalCriticConfig {
        agent_id: "critic".into(),
        trust: ExternalCriticTrust::HostForwardedReadOnly,
        require_independent_agent: false,
        model_id: model_id.map(str::to_string),
        root_model_id: Some(String::from("claude-sonnet-4")),
        mcp_servers: Vec::new(),
    }
}

fn model_option(values: &[(&str, &str)], current: &str) -> serde_json::Value {
    json!({
        "id": "model",
        "name": "Model",
        "category": "model",
        "type": "select",
        "currentValue": current,
        "options": values.iter().map(|(value, name)| json!({ "value": value, "name": name })).collect::<Vec<_>>(),
    })
}

fn mode_option(values: &[(&str, &str)], current: &str) -> serde_json::Value {
    json!({
        "id": "mode",
        "name": "Mode",
        "category": "mode",
        "type": "select",
        "currentValue": current,
        "options": values.iter().map(|(value, name)| json!({ "value": value, "name": name })).collect::<Vec<_>>(),
    })
}

fn write_file_evidence_report() -> String {
    let report = CritiqueReport {
        schema_version: 1,
        target: CritiqueTarget::Implementation,
        findings: vec![CritiqueFinding {
            key: String::from("finding-1"),
            severity: CritiqueSeverity::NonBlocking,
            issue: String::from("The reviewed path needs a guard."),
            impact: String::from("Callers may observe invalid state."),
            recommended_change: String::from("Validate the input before use."),
            confidence: FindingConfidence::High,
            evidence: vec![
                FindingEvidence::File(String::from("src/lib.rs")),
                FindingEvidence::Tool(String::from("read_file")),
            ],
        }],
    };
    serde_json::to_string(&report).unwrap()
}

#[tokio::test]
async fn two_agents_stay_separate_and_verified_report_can_feed_root_synthesis() {
    let root = ScriptedFake::new(root_script());
    let clean =
        serde_json::to_string(&CritiqueReport::clean(CritiqueTarget::Implementation)).unwrap();
    let critic = ScriptedFake::new(critic_script(clean));
    let (manager, _) = make_manager(&root, &critic);
    let broker = CriticAgentBroker::with_timeout(
        &manager,
        config(ExternalCriticTrust::SandboxEnforcedReadOnly),
        Some(TEST_TIMEOUT),
        revision_observer(),
    )
    .unwrap();
    let (_tx, rx) = watch::channel(false);
    let outcome = broker.critique(request(false), rx, None).await;
    let ExternalCritiqueOutcome::Completed(completed) = outcome else {
        panic!("verified report expected: {outcome:?}");
    };
    assert!(completed.report.report().findings.is_empty());
    assert!(!completed.stale);
    let critic_agent = critic.agent().await;
    manager.shutdown().await;
    critic_agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn critique_accepts_model_json_with_shared_thought_id_and_final_summary() {
    let root = ScriptedFake::new(root_script());
    let clean =
        serde_json::to_string(&CritiqueReport::clean(CritiqueTarget::Implementation)).unwrap();
    let final_message_id = format!("{}1", ee_agent_protocol::FINAL_RESPONSE_MESSAGE_ID_PREFIX);
    let critic = ScriptedFake::new(
        FakeAgentScript::new()
            .wait_for("initialize")
            .respond(json!({
                "protocolVersion": 1,
                "agentCapabilities": { "sessionCapabilities": { "close": {} } }
            }))
            .wait_for("session/new")
            .respond(json!({ "sessionId": "critic-s" }))
            .wait_for("session/prompt")
            .emit(wire::session_update(
                "critic-s",
                json!({
                    "sessionUpdate": "agent_thought_chunk",
                    "messageId": "critic-m",
                    "content": { "type": "text", "text": "draft {\"not\":\"the report\"}" }
                }),
            ))
            .emit(wire::session_update("critic-s", wire::agent_message_chunk("critic-m", &clean)))
            .emit(wire::session_update(
                "critic-s",
                wire::agent_message_chunk(&final_message_id, "{\"ui\":\"summary\"}"),
            ))
            .respond(json!({ "stopReason": "end_turn" }))
            .wait_for("session/close")
            .respond(json!({})),
    );
    let (manager, _) = make_manager(&root, &critic);
    let broker = CriticAgentBroker::with_timeout(
        &manager,
        config(ExternalCriticTrust::SandboxEnforcedReadOnly),
        Some(TEST_TIMEOUT),
        revision_observer(),
    )
    .unwrap();
    let (_tx, rx) = watch::channel(false);
    let outcome = broker.critique(request(false), rx, None).await;
    let ExternalCritiqueOutcome::Completed(completed) = outcome else {
        panic!("verified report expected: {outcome:?}");
    };
    assert!(completed.report.report().findings.is_empty());
    let critic_agent = critic.agent().await;
    manager.shutdown().await;
    critic_agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn malformed_report_is_quarantined_and_ephemeral_session_closes() {
    let root = ScriptedFake::new(root_script());
    let critic = ScriptedFake::new(
        FakeAgentScript::new()
            .wait_for("initialize")
            .respond(json!({
                "protocolVersion": 1,
                "agentCapabilities": { "sessionCapabilities": { "close": {} } }
            }))
            .wait_for("session/new")
            .respond(json!({ "sessionId": "critic-s" }))
            .wait_for("session/prompt")
            .emit(wire::session_update(
                "critic-s",
                wire::agent_message_chunk("critic-m1", "not json"),
            ))
            .respond(json!({ "stopReason": "end_turn" }))
            .wait_for("session/prompt")
            .emit(wire::session_update(
                "critic-s",
                wire::agent_message_chunk("critic-m2", "still not json"),
            ))
            .respond(json!({ "stopReason": "end_turn" }))
            .wait_for("session/close")
            .respond(json!({})),
    );
    let (manager, _) = make_manager(&root, &critic);
    let broker = CriticAgentBroker::with_timeout(
        &manager,
        config(ExternalCriticTrust::SandboxEnforcedReadOnly),
        Some(TEST_TIMEOUT),
        revision_observer(),
    )
    .unwrap();
    let (_tx, rx) = watch::channel(false);
    let outcome = broker.critique(request(false), rx, None).await;
    assert!(matches!(outcome, ExternalCritiqueOutcome::Quarantined { .. }));
    let critic_agent = critic.agent().await;
    assert_eq!(critic_agent.requests_by_method("session/prompt").len(), 2);
    tokio::time::timeout(TEST_TIMEOUT, async {
        while critic_agent.requests_by_method("session/close").is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("ephemeral session closes");
    manager.shutdown().await;
    critic_agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn malformed_report_recovers_on_one_shot_repair_turn() {
    let root = ScriptedFake::new(root_script());
    let clean =
        serde_json::to_string(&CritiqueReport::clean(CritiqueTarget::Implementation)).unwrap();
    let critic = ScriptedFake::new(
        FakeAgentScript::new()
            .wait_for("initialize")
            .respond(json!({
                "protocolVersion": 1,
                "agentCapabilities": { "sessionCapabilities": { "close": {} } }
            }))
            .wait_for("session/new")
            .respond(json!({ "sessionId": "critic-s" }))
            .wait_for("session/prompt")
            .emit(wire::session_update(
                "critic-s",
                wire::agent_message_chunk("critic-m1", "looks good overall"),
            ))
            .respond(json!({ "stopReason": "end_turn" }))
            .wait_for("session/prompt")
            .emit(wire::session_update("critic-s", wire::agent_message_chunk("critic-m2", &clean)))
            .respond(json!({ "stopReason": "end_turn" }))
            .wait_for("session/close")
            .respond(json!({})),
    );
    let (manager, _) = make_manager(&root, &critic);
    let broker = CriticAgentBroker::with_timeout(
        &manager,
        config(ExternalCriticTrust::SandboxEnforcedReadOnly),
        Some(TEST_TIMEOUT),
        revision_observer(),
    )
    .unwrap();
    let (_tx, rx) = watch::channel(false);
    let outcome = broker.critique(request(false), rx, None).await;
    assert!(matches!(outcome, ExternalCritiqueOutcome::Completed(_)), "{outcome:?}");
    let critic_agent = critic.agent().await;
    let prompts = critic_agent.requests_by_method("session/prompt");
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts[1]["params"]["prompt"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("failed strict verification")),
        "second prompt must be the bounded repair instruction"
    );
    manager.shutdown().await;
    critic_agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn critic_permissions_auto_allow_reads_and_deny_writes_without_deadlock() {
    #[derive(Debug)]
    struct AlwaysAskDecider;
    impl ee_agent_host::AcpPermissionDecider for AlwaysAskDecider {
        fn decide(
            &self,
            _context: &ee_agent_host::AcpPermissionContext<'_>,
        ) -> ee_agent_host::AcpPermissionDecision {
            ee_agent_host::AcpPermissionDecision::Ask
        }
    }

    let root_dir = std::env::temp_dir().canonicalize().unwrap();
    let root = ScriptedFake::new(root_script());
    let clean =
        serde_json::to_string(&CritiqueReport::clean(CritiqueTarget::Implementation)).unwrap();
    let read_path = root_dir.join("src/lib.rs");
    let critic = ScriptedFake::new(
        FakeAgentScript::new()
            .wait_for("initialize")
            .respond(json!({
                "protocolVersion": 1,
                "agentCapabilities": { "sessionCapabilities": { "close": {} } }
            }))
            .wait_for("session/new")
            .respond(json!({ "sessionId": "critic-s" }))
            .wait_for("session/prompt")
            .emit(json!({
                "jsonrpc": "2.0",
                "id": 901,
                "method": "session/request_permission",
                "params": {
                    "sessionId": "critic-s",
                    "toolCall": {
                        "toolCallId": "read-1",
                        "title": "Read src/lib.rs",
                        "name": "Read",
                        "kind": "read",
                        "locations": [{ "path": read_path.display().to_string() }]
                    },
                    "options": [
                        { "optionId": "allow_once", "name": "Allow", "kind": "allow_once" },
                        { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" }
                    ]
                }
            }))
            .wait_for_response(901)
            .emit(json!({
                "jsonrpc": "2.0",
                "id": 902,
                "method": "session/request_permission",
                "params": {
                    "sessionId": "critic-s",
                    "toolCall": {
                        "toolCallId": "write-1",
                        "title": "Edit src/lib.rs",
                        "name": "Edit",
                        "kind": "edit",
                        "locations": [{ "path": read_path.display().to_string() }]
                    },
                    "options": [
                        { "optionId": "allow_once", "name": "Allow", "kind": "allow_once" },
                        { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" }
                    ]
                }
            }))
            .wait_for_response(902)
            .emit(wire::session_update("critic-s", wire::agent_message_chunk("critic-m", &clean)))
            .respond(json!({ "stopReason": "end_turn" }))
            .wait_for("session/close")
            .respond(json!({})),
    );
    let (manager, _) = make_manager(&root, &critic);
    manager.set_acp_permission_decider(Some(Arc::new(AlwaysAskDecider)));
    let broker = CriticAgentBroker::with_timeout(
        &manager,
        config(ExternalCriticTrust::HostForwardedReadOnly),
        Some(TEST_TIMEOUT),
        revision_observer(),
    )
    .unwrap();
    let mut req = request(false);
    req.worktree_roots = vec![root_dir];
    let (_tx, rx) = watch::channel(false);
    let outcome = broker.critique(req, rx, None).await;
    assert!(matches!(outcome, ExternalCritiqueOutcome::Completed(_)), "{outcome:?}");

    let critic_agent = critic.agent().await;
    let read_reply = critic_agent.response_with_id(901).expect("read reply");
    let write_reply = critic_agent.response_with_id(902).expect("write reply");
    assert_eq!(read_reply["result"]["outcome"]["optionId"], "allow_once");
    assert_eq!(write_reply["result"]["outcome"]["optionId"], "reject_once");
    manager.shutdown().await;
    critic_agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn large_external_response_is_verified_without_truncation_or_quarantine() {
    let root = ScriptedFake::new(root_script());
    let mut report = CritiqueReport::clean(CritiqueTarget::Implementation);
    for index in 0..40 {
        report.findings.push(CritiqueFinding {
            key: format!("finding-{index}"),
            severity: CritiqueSeverity::Suggestion,
            issue: "x".repeat(1024),
            impact: "y".repeat(1024),
            recommended_change: "z".repeat(1024),
            confidence: FindingConfidence::Medium,
            evidence: vec![FindingEvidence::File(String::from("src/lib.rs"))],
        });
    }
    let critic = ScriptedFake::new(critic_script(serde_json::to_string(&report).unwrap()));
    let (manager, _) = make_manager(&root, &critic);
    let broker = CriticAgentBroker::with_timeout(
        &manager,
        config(ExternalCriticTrust::SandboxEnforcedReadOnly),
        Some(TEST_TIMEOUT),
        revision_observer(),
    )
    .unwrap();
    let mut request = request(false);
    request.observed_evidence.files.insert(String::from("src/lib.rs"));
    let (_tx, rx) = watch::channel(false);
    let outcome = broker.critique(request, rx, None).await;
    let ExternalCritiqueOutcome::Completed(completed) = outcome else {
        panic!("large report must verify: {outcome:?}");
    };
    assert_eq!(completed.report.report().findings.len(), 40);
    let critic_agent = critic.agent().await;
    manager.shutdown().await;
    critic_agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn no_timeout_allows_a_slow_response_to_complete() {
    let root = ScriptedFake::new(root_script());
    let tool = CritiqueReport::clean(CritiqueTarget::Implementation);
    let critic = ScriptedFake::new(critic_script(serde_json::to_string(&tool).unwrap()));
    let (manager, _) = make_manager(&root, &critic);
    let broker = CriticAgentBroker::new(
        &manager,
        config(ExternalCriticTrust::SandboxEnforcedReadOnly),
        revision_observer(),
    )
    .unwrap();
    let (_tx, rx) = watch::channel(false);
    assert!(matches!(
        broker.critique(request(false), rx, None).await,
        ExternalCritiqueOutcome::Completed(_)
    ));
    let critic_agent = critic.agent().await;
    manager.shutdown().await;
    critic_agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn cancellation_propagates_and_closes_critic_process() {
    let root = ScriptedFake::new(root_script());
    let critic = ScriptedFake::new(
        FakeAgentScript::new()
            .wait_for("initialize")
            .respond(json!({ "protocolVersion": 1, "agentCapabilities": {} }))
            .wait_for("session/new")
            .respond(json!({ "sessionId": "critic-s" }))
            .wait_for("session/prompt")
            .wait_for("session/cancel"),
    );
    let (manager, _) = make_manager(&root, &critic);
    let broker = CriticAgentBroker::with_timeout(
        &manager,
        config(ExternalCriticTrust::SandboxEnforcedReadOnly),
        Some(TEST_TIMEOUT),
        revision_observer(),
    )
    .unwrap();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let run = tokio::spawn(async move { broker.critique(request(false), cancel_rx, None).await });
    let critic_agent = critic.agent().await;
    tokio::time::timeout(TEST_TIMEOUT, async {
        while critic_agent.requests_by_method("session/prompt").is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("critic prompt starts");
    cancel_tx.send(true).unwrap();
    assert!(matches!(run.await.unwrap(), ExternalCritiqueOutcome::Cancelled));
    assert_eq!(critic_agent.requests_by_method("session/cancel").len(), 1);
    manager.shutdown().await;
    critic_agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn stale_revision_and_unsafe_workspace_roots_fail_before_process_start() {
    let root = ScriptedFake::new(root_script());
    let clean =
        serde_json::to_string(&CritiqueReport::clean(CritiqueTarget::Implementation)).unwrap();
    let critic = ScriptedFake::new(critic_script(clean));
    let (manager, _) = make_manager(&root, &critic);
    let broker = CriticAgentBroker::new(
        &manager,
        config(ExternalCriticTrust::SandboxEnforcedReadOnly),
        revision_observer(),
    )
    .unwrap();

    let (_tx, rx) = watch::channel(false);
    assert!(matches!(
        broker.critique(request(true), rx, None).await,
        ExternalCritiqueOutcome::Unavailable(
            ExternalCriticUnavailable::AutomaticRequiresEnforcedReadOnly
        )
    ));
    assert!(!critic.spawned(), "configured trust label alone cannot enable automatic critique");

    let mut stale = request(false);
    stale.revision = "rev-0".into();
    let (_tx, rx) = watch::channel(false);
    assert!(matches!(
        broker.critique(stale, rx, None).await,
        ExternalCritiqueOutcome::Unavailable(ExternalCriticUnavailable::InvalidRequest(_))
    ));

    let mut escaped = request(false);
    escaped.worktree_roots = vec![PathBuf::from("/work/../escape")];
    let (_tx, rx) = watch::channel(false);
    assert!(matches!(
        broker.critique(escaped, rx, None).await,
        ExternalCritiqueOutcome::Unavailable(ExternalCriticUnavailable::InvalidRequest(_))
    ));

    let temp = tempfile::tempdir().unwrap();
    let real = temp.path().join("real");
    std::fs::create_dir(&real).unwrap();
    #[cfg(unix)]
    {
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let mut symlinked = request(false);
        symlinked.worktree_roots = vec![link.clone()];
        let (_tx, rx) = watch::channel(false);
        assert!(matches!(
            broker.critique(symlinked, rx, None).await,
            ExternalCritiqueOutcome::Unavailable(ExternalCriticUnavailable::InvalidRequest(_))
        ));

        let mut dangling_below_symlink = request(false);
        dangling_below_symlink.worktree_roots = vec![link.join("not-created")];
        let (_tx, rx) = watch::channel(false);
        assert!(matches!(
            broker.critique(dangling_below_symlink, rx, None).await,
            ExternalCritiqueOutcome::Unavailable(ExternalCriticUnavailable::InvalidRequest(_))
        ));

        let dangling = temp.path().join("dangling");
        std::os::unix::fs::symlink(temp.path().join("missing-target"), &dangling).unwrap();
        let mut dangling_symlink = request(false);
        dangling_symlink.worktree_roots = vec![dangling];
        let (_tx, rx) = watch::channel(false);
        assert!(matches!(
            broker.critique(dangling_symlink, rx, None).await,
            ExternalCritiqueOutcome::Unavailable(ExternalCriticUnavailable::InvalidRequest(_))
        ));
    }
    assert!(!critic.spawned());
    assert!(
        broker
            .events()
            .iter()
            .all(|event| matches!(event, ee_agent_orchestrator::CriticEvent::Skipped { .. }))
    );
}

#[tokio::test]
async fn revision_change_during_critique_marks_verified_output_stale() {
    let root = ScriptedFake::new(root_script());
    let clean =
        serde_json::to_string(&CritiqueReport::clean(CritiqueTarget::Implementation)).unwrap();
    let critic = ScriptedFake::new(critic_script(clean));
    let (manager, _) = make_manager(&root, &critic);
    let broker = CriticAgentBroker::new(
        &manager,
        config(ExternalCriticTrust::HostForwardedReadOnly),
        Arc::new(AdvancingRevision(AtomicUsize::new(0))),
    )
    .unwrap();
    let (_tx, rx) = watch::channel(false);
    let outcome = broker.critique(request(false), rx, None).await;
    let ExternalCritiqueOutcome::Completed(completed) = outcome else {
        panic!("revision drift must preserve verified findings")
    };
    assert!(completed.stale, "drifted workspace is marked stale");
    assert!(matches!(
        broker.events().last(),
        Some(ee_agent_orchestrator::CriticEvent::Completed { .. })
    ));
    let critic_agent = critic.agent().await;
    manager.shutdown().await;
    critic_agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn timeout_is_distinct_from_cancellation_and_emits_terminal_event() {
    let root = ScriptedFake::new(root_script());
    let critic = ScriptedFake::new(
        FakeAgentScript::new()
            .wait_for("initialize")
            .respond(json!({ "protocolVersion": 1, "agentCapabilities": {} }))
            .wait_for("session/new")
            .respond(json!({ "sessionId": "critic-s" }))
            .wait_for("session/prompt")
            .wait_for("session/cancel"),
    );
    let (manager, _) = make_manager(&root, &critic);
    let broker = CriticAgentBroker::with_timeout(
        &manager,
        config(ExternalCriticTrust::HostForwardedReadOnly),
        Some(Duration::from_millis(20)),
        revision_observer(),
    )
    .unwrap();
    let (_tx, rx) = watch::channel(false);
    assert!(matches!(
        broker.critique(request(false), rx, None).await,
        ExternalCritiqueOutcome::TimedOut
    ));
    assert!(matches!(
        broker.events().last(),
        Some(ee_agent_orchestrator::CriticEvent::Failed {
            reason: ee_agent_orchestrator::CriticSafeReason::Timeout,
            ..
        })
    ));
    let critic_agent = critic.agent().await;
    manager.shutdown().await;
    critic_agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn critic_write_attempt_fails_closed_and_unsandboxed_automatic_never_starts() {
    let root = ScriptedFake::new(root_script());
    let clean =
        serde_json::to_string(&CritiqueReport::clean(CritiqueTarget::Implementation)).unwrap();
    let critic = ScriptedFake::new(
        FakeAgentScript::new()
            .wait_for("initialize")
            .respond(json!({ "protocolVersion": 1, "agentCapabilities": {} }))
            .wait_for("session/new")
            .respond(json!({ "sessionId": "critic-s" }))
            .wait_for("session/prompt")
            .emit(json!({
                "jsonrpc": "2.0",
                "id": 700,
                "method": "fs/write_text_file",
                "params": {
                    "sessionId": "critic-s",
                    "path": "/work/owned.txt",
                    "content": "mutation"
                }
            }))
            .wait_for_response(700)
            .emit(wire::session_update("critic-s", wire::agent_message_chunk("critic-m", &clean)))
            .respond(json!({ "stopReason": "end_turn" })),
    );
    let (manager, handler) = make_manager(&root, &critic);
    let broker = CriticAgentBroker::new(
        &manager,
        config(ExternalCriticTrust::HostForwardedReadOnly),
        revision_observer(),
    )
    .unwrap();

    let mut same_agent = request(false);
    same_agent.root_agent_id = "critic".into();
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    assert!(matches!(
        broker.critique(same_agent, cancel_rx, None).await,
        ExternalCritiqueOutcome::Unavailable(ExternalCriticUnavailable::SameAgentRejected(_))
    ));
    assert!(!critic.spawned(), "independent-id rejection stays lazy");

    let mut oversized = request(false);
    oversized.untrusted_context = "x".repeat(ee_agent_host::MAX_EXTERNAL_CRITIC_CONTEXT_BYTES + 1);
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    assert!(matches!(
        broker.critique(oversized, cancel_rx, None).await,
        ExternalCritiqueOutcome::Unavailable(ExternalCriticUnavailable::InvalidRequest(_))
    ));
    assert!(!critic.spawned(), "oversized context cannot start critic process");

    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let skipped = broker.critique(request(true), cancel_rx, None).await;
    assert!(matches!(
        skipped,
        ExternalCritiqueOutcome::Unavailable(
            ExternalCriticUnavailable::AutomaticRequiresEnforcedReadOnly
        )
    ));
    assert!(!critic.spawned(), "unsafe automatic mode cannot start critic process");

    let (_cancel_tx, cancel_rx) = watch::channel(false);
    assert!(matches!(
        broker.critique(request(false), cancel_rx, None).await,
        ExternalCritiqueOutcome::Completed(_)
    ));
    let critic_agent = critic.agent().await;
    let denial = critic_agent.response_with_id(700).expect("write denial response");
    assert!(denial.get("error").is_some(), "write must fail: {denial}");
    assert!(handler.seen().is_empty(), "denied mutation never reaches editor handler");
    manager.shutdown().await;
    critic_agent.join(TEST_TIMEOUT).await;
}

fn model_set_script(report: String, session_response: serde_json::Value) -> FakeAgentScript {
    FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({
            "protocolVersion": 1,
            "agentCapabilities": { "sessionCapabilities": { "close": {} } }
        }))
        .wait_for("session/new")
        .respond(session_response)
        .wait_for("session/set_config_option")
        .respond(json!({ "configOptions": [] }))
        .wait_for("session/prompt")
        .emit(wire::session_update("critic-s", wire::agent_message_chunk("critic-m", &report)))
        .respond(json!({ "stopReason": "end_turn" }))
        .wait_for("session/close")
        .respond(json!({}))
}

#[tokio::test]
async fn v1_same_provider_critic_applies_an_explicit_model_config_option() {
    let root = ScriptedFake::new(root_script());
    let clean =
        serde_json::to_string(&CritiqueReport::clean(CritiqueTarget::Implementation)).unwrap();
    let critic = ScriptedFake::new(model_set_script(
        clean,
        json!({
            "sessionId": "critic-s",
            "configOptions": [model_option(&[("claude-sonnet-4", "Sonnet"), ("gpt-5", "GPT-5")], "claude-sonnet-4")]
        }),
    ));
    let (manager, _) = make_manager(&root, &critic);
    let pool = CriticWarmPool::new(manager.clone());
    let broker = pool
        .broker(same_provider_config(Some("gpt-5")), Some(TEST_TIMEOUT), revision_observer())
        .unwrap();
    let (_tx, rx) = watch::channel(false);
    assert!(matches!(
        broker.critique(request(false), rx, None).await,
        ExternalCritiqueOutcome::Completed(_)
    ));
    let critic_agent = critic.agent().await;
    let set = critic_agent.requests_by_method("session/set_config_option");
    assert_eq!(set.len(), 1, "model option applied once");
    let params = &set[0]["params"];
    assert_eq!(params.get("configId").and_then(|v| v.as_str()), Some("model"));
    assert_eq!(params.get("value").and_then(|v| v.as_str()), Some("gpt-5"));
    pool.clear().await;
    manager.shutdown().await;
    critic_agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn v2_same_provider_critic_applies_an_explicit_model_config_option() {
    let root = ScriptedFake::new(root_script());
    let clean =
        serde_json::to_string(&CritiqueReport::clean(CritiqueTarget::Implementation)).unwrap();
    let critic = ScriptedFake::new(
        FakeAgentScript::new()
            .wait_for("initialize")
            .respond(json!({
                "protocolVersion": 2,
                "info": { "name": "fake-agent-v2", "version": "1.0.0" },
                "capabilities": { "session": { "mcp": { "stdio": {}, "acp": {} } } },
                "authMethods": [],
            }))
            .wait_for("session/new")
            .respond(json!({
                "sessionId": "critic-s",
                "configOptions": [{
                    "configId": "model",
                    "name": "Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "claude-sonnet-4",
                    "options": [
                        { "value": "claude-sonnet-4", "name": "Sonnet" },
                        { "value": "gpt-5", "name": "GPT-5" }
                    ]
                }]
            }))
            .wait_for("session/set_config_option")
            .respond(json!({ "configOptions": [] }))
            .wait_for("session/prompt")
            .respond(json!({ "messageId": "msg_user-1" }))
            .emit(wire::session_update(
                "critic-s",
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": "m-1",
                    "content": { "type": "text", "text": clean }
                }),
            ))
            .emit(wire::session_update(
                "critic-s",
                json!({
                    "sessionUpdate": "state_update",
                    "state": "idle",
                    "stopReason": "end_turn"
                }),
            ))
            .wait_for("session/close")
            .respond(json!({})),
    );
    let (manager, _) = make_manager_with(&root, &critic, ProtocolPreference::V2);
    let pool = CriticWarmPool::new(manager.clone());
    let broker = pool
        .broker(same_provider_config(Some("gpt-5")), Some(TEST_TIMEOUT), revision_observer())
        .unwrap();
    let (_tx, rx) = watch::channel(false);
    let outcome = broker.critique(request(false), rx, None).await;
    assert!(
        matches!(&outcome, ExternalCritiqueOutcome::Completed(_)),
        "v2 critique failed: {outcome:?}"
    );
    let critic_agent = critic.agent().await;
    let set = critic_agent.requests_by_method("session/set_config_option");
    assert_eq!(set.len(), 1, "v2 model option applied once");
    assert_eq!(set[0]["params"].get("value").and_then(|v| v.as_str()), Some("gpt-5"));
    pool.clear().await;
    manager.shutdown().await;
    critic_agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn auto_model_pick_uses_flat_and_grouped_contrasting_choices() {
    let root = ScriptedFake::new(root_script());
    let clean =
        serde_json::to_string(&CritiqueReport::clean(CritiqueTarget::Implementation)).unwrap();
    let flat = ScriptedFake::new(model_set_script(
        clean.clone(),
        json!({
            "sessionId": "critic-s",
            "configOptions": [model_option(&[("claude-sonnet-4", "Sonnet"), ("gpt-5", "GPT-5")], "claude-sonnet-4")]
        }),
    ));
    let (manager, _) = make_manager(&root, &flat);
    let pool = CriticWarmPool::new(manager.clone());
    let broker =
        pool.broker(same_provider_config(None), Some(TEST_TIMEOUT), revision_observer()).unwrap();
    let (_tx, rx) = watch::channel(false);
    assert!(matches!(
        broker.critique(request(false), rx, None).await,
        ExternalCritiqueOutcome::Completed(_)
    ));
    let agent = flat.agent().await;
    assert_eq!(
        agent.requests_by_method("session/set_config_option")[0]["params"]
            .get("value")
            .and_then(|v| v.as_str()),
        Some("gpt-5")
    );
    pool.clear().await;
    manager.shutdown().await;
    agent.join(TEST_TIMEOUT).await;

    let grouped = ScriptedFake::new(model_set_script(
        clean,
        json!({
            "sessionId": "critic-s",
            "configOptions": [{
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "claude-sonnet-4",
                "options": [
                    { "group": "anthropic", "name": "Anthropic", "options": [{ "value": "claude-sonnet-4", "name": "Sonnet" }] },
                    { "group": "openai", "name": "OpenAI", "options": [{ "value": "gpt-5", "name": "GPT-5" }] }
                ]
            }]
        }),
    ));
    let (manager, _) = make_manager(&root, &grouped);
    let pool = CriticWarmPool::new(manager.clone());
    let broker =
        pool.broker(same_provider_config(None), Some(TEST_TIMEOUT), revision_observer()).unwrap();
    let (_tx, rx) = watch::channel(false);
    assert!(matches!(
        broker.critique(request(false), rx, None).await,
        ExternalCritiqueOutcome::Completed(_)
    ));
    let agent = grouped.agent().await;
    assert_eq!(
        agent.requests_by_method("session/set_config_option")[0]["params"]
            .get("value")
            .and_then(|v| v.as_str()),
        Some("gpt-5")
    );
    pool.clear().await;
    manager.shutdown().await;
    agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn auto_model_pick_reports_no_contrasting_model() {
    let root = ScriptedFake::new(root_script());
    let critic = ScriptedFake::new(
        FakeAgentScript::new()
            .wait_for("initialize")
            .respond(json!({
                "protocolVersion": 1,
                "agentCapabilities": { "sessionCapabilities": { "close": {} } }
            }))
            .wait_for("session/new")
            .respond(json!({
                "sessionId": "critic-s",
                "configOptions": [model_option(&[("claude-sonnet-4", "Sonnet"), ("claude-opus-4", "Opus")], "claude-sonnet-4")]
            }))
            .wait_for("session/close")
            .respond(json!({})),
    );
    let (manager, _) = make_manager(&root, &critic);
    let pool = CriticWarmPool::new(manager.clone());
    let broker =
        pool.broker(same_provider_config(None), Some(TEST_TIMEOUT), revision_observer()).unwrap();
    let (_tx, rx) = watch::channel(false);
    assert!(matches!(
        broker.critique(request(false), rx, None).await,
        ExternalCritiqueOutcome::Unavailable(ExternalCriticUnavailable::NoContrastingModel)
    ));
    let agent = critic.agent().await;
    assert!(agent.requests_by_method("session/prompt").is_empty());
    pool.clear().await;
    manager.shutdown().await;
    agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn advertised_read_only_mode_upgrades_attribution_and_fallback_warns() {
    let root = ScriptedFake::new(root_script());
    let clean =
        serde_json::to_string(&CritiqueReport::clean(CritiqueTarget::Implementation)).unwrap();
    let critic = ScriptedFake::new(
        FakeAgentScript::new()
            .wait_for("initialize")
            .respond(json!({
                "protocolVersion": 1,
                "agentCapabilities": { "sessionCapabilities": { "close": {} } }
            }))
            .wait_for("session/new")
            .respond(json!({
                "sessionId": "critic-s",
                "configOptions": [
                    model_option(&[("claude-sonnet-4", "Sonnet"), ("gpt-5", "GPT-5")], "claude-sonnet-4"),
                    mode_option(&[("ask", "Ask"), ("write", "Write")], "write")
                ]
            }))
            .wait_for("session/set_config_option")
            .respond(json!({
                "configOptions": [
                    model_option(&[("claude-sonnet-4", "Sonnet"), ("gpt-5", "GPT-5")], "gpt-5"),
                    mode_option(&[("ask", "Ask"), ("write", "Write")], "write")
                ]
            }))
            .wait_for("session/set_config_option")
            .respond(json!({
                "configOptions": [mode_option(&[("ask", "Ask"), ("write", "Write")], "ask")]
            }))
            .wait_for("session/prompt")
            .emit(wire::session_update("critic-s", wire::agent_message_chunk("critic-m", &clean)))
            .respond(json!({ "stopReason": "end_turn" }))
            .wait_for("session/close")
            .respond(json!({})),
    );
    let (manager, _) = make_manager(&root, &critic);
    let pool = CriticWarmPool::new(manager.clone());
    let broker = pool
        .broker(same_provider_config(Some("gpt-5")), Some(TEST_TIMEOUT), revision_observer())
        .unwrap();
    let (_tx, rx) = watch::channel(false);
    let outcome = broker.critique(request(false), rx, None).await;
    let ExternalCritiqueOutcome::Completed(completed) = outcome else {
        panic!("verified criticism expected: {outcome:?}");
    };
    assert_eq!(
        completed.attribution.trust,
        ExternalCriticTrust::AgentVerifiedReadOnly { mode_id: String::from("ask") }
    );
    assert!(completed.attribution.warning.is_none());
    pool.clear().await;
    let agent = critic.agent().await;
    manager.shutdown().await;
    agent.join(TEST_TIMEOUT).await;

    let fallback = ScriptedFake::new(critic_script(clean));
    let (manager, _) = make_manager(&root, &fallback);
    let broker = CriticAgentBroker::with_timeout(
        &manager,
        config(ExternalCriticTrust::HostForwardedReadOnly),
        Some(TEST_TIMEOUT),
        revision_observer(),
    )
    .unwrap();
    let (_tx, rx) = watch::channel(false);
    let ExternalCritiqueOutcome::Completed(completed) =
        broker.critique(request(false), rx, None).await
    else {
        panic!("verified criticism expected");
    };
    assert_eq!(completed.attribution.trust, ExternalCriticTrust::HostForwardedReadOnly);
    assert!(completed.attribution.warning.is_some());
    let agent = fallback.agent().await;
    manager.shutdown().await;
    agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn sequential_critiques_reuse_one_warm_critic_subprocess() {
    let root = ScriptedFake::new(root_script());
    let clean =
        serde_json::to_string(&CritiqueReport::clean(CritiqueTarget::Implementation)).unwrap();
    let critic = ScriptedFake::new(
        FakeAgentScript::new()
            .wait_for("initialize")
            .respond(json!({
                "protocolVersion": 1,
                "agentCapabilities": { "sessionCapabilities": { "close": {} } }
            }))
            .wait_for("session/new")
            .respond(json!({ "sessionId": "critic-s1" }))
            .wait_for("session/prompt")
            .emit(wire::session_update("critic-s1", wire::agent_message_chunk("critic-m", &clean)))
            .respond(json!({ "stopReason": "end_turn" }))
            .wait_for("session/close")
            .respond(json!({}))
            .wait_for("session/new")
            .respond(json!({ "sessionId": "critic-s2" }))
            .wait_for("session/prompt")
            .emit(wire::session_update("critic-s2", wire::agent_message_chunk("critic-m", &clean)))
            .respond(json!({ "stopReason": "end_turn" }))
            .wait_for("session/close")
            .respond(json!({})),
    );
    let (manager, _) = make_manager(&root, &critic);
    let pool = CriticWarmPool::new(manager.clone());
    for _ in 0..2 {
        let broker = pool
            .broker(
                config(ExternalCriticTrust::SandboxEnforcedReadOnly),
                Some(TEST_TIMEOUT),
                revision_observer(),
            )
            .unwrap();
        let (_tx, rx) = watch::channel(false);
        assert!(matches!(
            broker.critique(request(false), rx, None).await,
            ExternalCritiqueOutcome::Completed(_)
        ));
    }
    let agent = critic.agent().await;
    assert_eq!(agent.requests_by_method("initialize").len(), 1, "warm process reused");
    assert_eq!(agent.requests_by_method("session/new").len(), 2, "ephemeral sessions differ");
    assert_eq!(agent.requests_by_method("session/close").len(), 2, "each session closed");
    pool.clear().await;
    manager.shutdown().await;
    agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn warm_critic_pool_denies_write_requests_at_the_inbound_boundary() {
    let root = ScriptedFake::new(root_script());
    let clean =
        serde_json::to_string(&CritiqueReport::clean(CritiqueTarget::Implementation)).unwrap();
    let critic = ScriptedFake::new(critic_script_with_write_attempt(clean));
    let (manager, handler) = make_manager(&root, &critic);
    let pool = CriticWarmPool::new(manager.clone());
    let broker = pool
        .broker(
            config(ExternalCriticTrust::SandboxEnforcedReadOnly),
            Some(TEST_TIMEOUT),
            revision_observer(),
        )
        .unwrap();
    let (_tx, rx) = watch::channel(false);
    let ExternalCritiqueOutcome::Completed(completed) =
        broker.critique(request(false), rx, None).await
    else {
        panic!("verified criticism expected even after a denied write");
    };
    assert!(completed.report.report().findings.is_empty());
    let forwarded_writes = handler
        .seen()
        .into_iter()
        .filter(|request| matches!(request, ClientRequest::WriteTextFile(_)))
        .count();
    assert_eq!(forwarded_writes, 0, "warm critic must never forward a write request");
    pool.clear().await;
    manager.shutdown().await;
    let agent = critic.agent().await;
    agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn critic_inspected_read_only_files_and_tools_enter_observed_evidence() {
    let root = ScriptedFake::new(root_script());
    let report = write_file_evidence_report();
    let critic = ScriptedFake::new(
        FakeAgentScript::new()
            .wait_for("initialize")
            .respond(json!({
                "protocolVersion": 1,
                "agentCapabilities": { "sessionCapabilities": { "close": {} } }
            }))
            .wait_for("session/new")
            .respond(json!({ "sessionId": "critic-s" }))
            .wait_for("session/prompt")
            .emit(wire::session_update(
                "critic-s",
                json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "t1",
                    "title": "Reading src/lib.rs",
                    "name": "read_file",
                    "kind": "read",
                    "status": "in_progress",
                    "locations": [{ "path": "/work/src/lib.rs" }]
                }),
            ))
            .emit(wire::session_update("critic-s", wire::agent_message_chunk("critic-m", &report)))
            .respond(json!({ "stopReason": "end_turn" }))
            .wait_for("session/close")
            .respond(json!({})),
    );
    let (manager, _) = make_manager(&root, &critic);
    let broker = CriticAgentBroker::with_timeout(
        &manager,
        config(ExternalCriticTrust::SandboxEnforcedReadOnly),
        Some(TEST_TIMEOUT),
        revision_observer(),
    )
    .unwrap();
    let (_tx, rx) = watch::channel(false);
    let outcome = broker.critique(request(false), rx, None).await;
    let ExternalCritiqueOutcome::Completed(completed) = outcome else {
        panic!("inspected evidence must satisfy the verifier: {outcome:?}");
    };
    assert_eq!(completed.report.report().findings.len(), 1);
    let agent = critic.agent().await;
    manager.shutdown().await;
    agent.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn critic_progress_events_stream_in_order_and_stop_cleanly() {
    let root = ScriptedFake::new(root_script());
    let clean =
        serde_json::to_string(&CritiqueReport::clean(CritiqueTarget::Implementation)).unwrap();
    let critic = ScriptedFake::new(
        FakeAgentScript::new()
            .wait_for("initialize")
            .respond(json!({
                "protocolVersion": 1,
                "agentCapabilities": { "sessionCapabilities": { "close": {} } }
            }))
            .wait_for("session/new")
            .respond(json!({ "sessionId": "critic-s" }))
            .wait_for("session/prompt")
            .emit(wire::session_update(
                "critic-s",
                json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "t1",
                    "title": "Reading src/lib.rs",
                    "name": "read_file",
                    "kind": "read",
                    "status": "completed",
                    "locations": [{ "path": "/work/src/lib.rs" }]
                }),
            ))
            .emit(wire::session_update("critic-s", wire::agent_message_chunk("critic-m", &clean)))
            .respond(json!({ "stopReason": "end_turn" }))
            .wait_for("session/close")
            .respond(json!({})),
    );
    let (manager, _) = make_manager(&root, &critic);
    let broker = CriticAgentBroker::with_timeout(
        &manager,
        config(ExternalCriticTrust::SandboxEnforcedReadOnly),
        Some(TEST_TIMEOUT),
        revision_observer(),
    )
    .unwrap();
    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
    let (_tx, rx) = watch::channel(false);
    assert!(matches!(
        broker.critique(request(false), rx, Some(progress_tx)).await,
        ExternalCritiqueOutcome::Completed(_)
    ));
    let mut events = Vec::new();
    while let Ok(event) = progress_rx.try_recv() {
        events.push(event);
    }
    assert!(matches!(events.first(), Some(CriticProgressEvent::Connecting)));
    assert!(matches!(events.get(1), Some(CriticProgressEvent::SessionReady { .. })));
    assert!(events.iter().any(|event| matches!(event, CriticProgressEvent::ToolActivity { .. })));
    assert!(matches!(events.last(), Some(CriticProgressEvent::Verifying)));
    let agent = critic.agent().await;
    manager.shutdown().await;
    agent.join(TEST_TIMEOUT).await;
}
