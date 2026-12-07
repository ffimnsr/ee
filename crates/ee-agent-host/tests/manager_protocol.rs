//! Per-agent ACP protocol selection reaches the real `initialize` handshake.
//!
//! `AgentManagerConfig::protocols` is the runtime seam behind
//! `[agents.servers.<id>] protocol = "auto" | "v1" | "v2"`; these tests prove
//! explicit overrides pin the surface and that the default auto preference
//! probes v2 before reconnecting on v1.

use std::sync::{Arc, Mutex};

use ee_agent_host::fake::{FakeAgent, FakeAgentScript, FakeAgentTransport};
use ee_agent_host::{
    AgentManager, AgentManagerConfig, AgentProcessConfig, DenyAllHandler, FakeTransportFactory,
    HandlerCapabilities, ProtocolPreference, RecordingHandler,
};
use serde_json::json;
use tokio::sync::mpsc;

/// Fake transport factory that keeps every spawned agent handle for request
/// assertions (auto negotiation can spawn more than one connection).
#[derive(Clone)]
struct OneFake {
    script: FakeAgentScript,
    handles: Arc<Mutex<Vec<FakeAgent>>>,
}

impl OneFake {
    fn new(script: FakeAgentScript) -> Self {
        Self { script, handles: Arc::new(Mutex::new(Vec::new())) }
    }

    fn handle(&self) -> FakeAgent {
        self.handles
            .lock()
            .expect("fake handle poisoned")
            .last()
            .cloned()
            .expect("fake agent spawned")
    }

    fn handles(&self) -> Vec<FakeAgent> {
        self.handles.lock().expect("fake handle poisoned").clone()
    }
}

impl FakeTransportFactory for OneFake {
    fn build(&self) -> FakeAgentTransport {
        let (agent, transport) = FakeAgent::spawn(self.script.clone());
        self.handles.lock().expect("fake handle poisoned").push(agent);
        transport
    }
}

fn v1_script() -> FakeAgentScript {
    FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({ "protocolVersion": 1, "agentCapabilities": {} }))
}

fn v2_script() -> FakeAgentScript {
    FakeAgentScript::new().wait_for("initialize").respond(json!({
        "protocolVersion": 2,
        "info": { "name": "fake-agent-v2", "version": "1.0.0" },
        "capabilities": { "session": {} },
        "authMethods": [],
    }))
}

#[tokio::test]
async fn per_agent_protocol_override_selects_v2_initialize() {
    let v2 = OneFake::new(v2_script());
    let v1 = OneFake::new(v1_script());
    let mut config = AgentManagerConfig::default();
    config.agents.insert("v2-agent".into(), AgentProcessConfig::new("unused-v2"));
    config.agents.insert("v1-agent".into(), AgentProcessConfig::new("unused-v1"));
    config.protocols.insert("v2-agent".into(), ProtocolPreference::V2);
    config.fake_transports.insert("v2-agent".into(), Arc::new(v2.clone()));
    config.fake_transports.insert("v1-agent".into(), Arc::new(v1.clone()));
    let (events, mut events_rx) = mpsc::unbounded_channel();
    let manager = AgentManager::new(config, Arc::new(DenyAllHandler), events);

    let v2_connection = manager.connection("v2-agent").await.expect("v2 agent connects");
    v2_connection.wait_ready().await.expect("v2 handshake succeeds");
    let v1_connection = manager.connection("v1-agent").await.expect("v1 agent connects");
    v1_connection.wait_ready().await.expect("v1 handshake succeeds");

    let v2_fake = v2.handle();
    let v2_initialize = v2_fake.requests_by_method("initialize").pop().expect("v2 initialize");
    assert_eq!(v2_initialize["params"]["protocolVersion"], 2);
    assert!(v2_initialize["params"].get("clientCapabilities").is_none());

    let v1_fake = v1.handle();
    let v1_initialize = v1_fake.requests_by_method("initialize").pop().expect("v1 initialize");
    assert_eq!(v1_initialize["params"]["protocolVersion"], 1);
    assert!(
        v1_initialize["params"].get("clientCapabilities").is_some(),
        "v1 must keep the legacy client capability shape"
    );

    let v1_attempts = v1.handles();
    assert_eq!(v1_attempts.len(), 2, "auto must probe v2, then reconnect with v1");
    let probe = v1_attempts[0].requests_by_method("initialize");
    assert_eq!(
        probe.first().expect("auto probe sent initialize")["params"]["protocolVersion"],
        2,
        "auto must probe v2 first"
    );
    assert_eq!(
        manager.negotiated_protocol_version("v1-agent"),
        Some(ee_agent_protocol::ProtocolVersion::V1),
        "negotiated version must be populated on the v1 fallback"
    );
    assert_eq!(
        manager.negotiated_protocol_version("v2-agent"),
        Some(ee_agent_protocol::ProtocolVersion::V2)
    );

    let (saw_failed_probe, saw_ready) =
        tokio::time::timeout(std::time::Duration::from_secs(5), async move {
            let mut failed = false;
            let mut readies = 0;
            while let Some(event) = events_rx.recv().await {
                if let ee_agent_host::AgentEvent::ConnectionStateChanged { state, .. } = event {
                    if matches!(state, ee_agent_host::AgentConnectionState::Failed(_)) {
                        failed = true;
                    }
                    if matches!(state, ee_agent_host::AgentConnectionState::Ready { .. }) {
                        readies += 1;
                        if readies == 2 {
                            break;
                        }
                    }
                }
            }
            (failed, readies == 2)
        })
        .await
        .expect("connection events");
    assert!(saw_ready, "the surviving v1 connection must publish Ready");
    assert!(!saw_failed_probe, "the discarded v2 probe must not publish a Failed state");

    v2_connection.close().await;
    v1_connection.close().await;
}

#[tokio::test]
async fn auto_reuses_one_process_when_initialize_is_replay_compatible() {
    let fake = OneFake::new(v1_script());
    let mut config = AgentManagerConfig::default();
    config.agents.insert("reuse-agent".into(), AgentProcessConfig::new("unused"));
    let handler = Arc::new(RecordingHandler::new(HandlerCapabilities {
        session_config_boolean: true,
        ..HandlerCapabilities::none()
    }));
    let (events, _rx) = mpsc::unbounded_channel();
    config.fake_transports.insert("reuse-agent".into(), Arc::new(fake.clone()));
    let manager = AgentManager::new(config, handler, events);

    let connection = manager.connection("reuse-agent").await.expect("auto connection");
    connection.wait_ready().await.expect("v1 fallback succeeds on the same process");
    assert_eq!(
        manager.negotiated_protocol_version("reuse-agent"),
        Some(ee_agent_protocol::ProtocolVersion::V1)
    );
    let attempts = fake.handles();
    assert_eq!(
        attempts.len(),
        1,
        "replay-compatible v1 fallback must reuse the already-spawned process"
    );
    let initialize = attempts[0].requests_by_method("initialize");
    assert_eq!(initialize.len(), 1, "the reused connection must not send a second initialize");
    assert_eq!(initialize[0]["params"]["protocolVersion"], 2);
    connection.close().await;
}

#[test]
fn manager_config_defaults_to_no_protocol_overrides() {
    let config = AgentManagerConfig::default();
    assert!(config.protocols.is_empty());
}

#[tokio::test]
async fn auto_selects_v2_when_the_agent_answers_v2() {
    let fake = OneFake::new(v2_script());
    let mut config = AgentManagerConfig::default();
    config.agents.insert("auto-agent".into(), AgentProcessConfig::new("unused"));
    config.fake_transports.insert("auto-agent".into(), Arc::new(fake.clone()));
    let (events, _rx) = mpsc::unbounded_channel();
    let manager = AgentManager::new(config, Arc::new(DenyAllHandler), events);

    let connection = manager.connection("auto-agent").await.expect("auto connection");
    connection.wait_ready().await.expect("v2 handshake succeeds");
    assert_eq!(
        manager.negotiated_protocol_version("auto-agent"),
        Some(ee_agent_protocol::ProtocolVersion::V2)
    );
    let attempts = fake.handles();
    assert_eq!(attempts.len(), 1, "a v2 answer must not trigger a fallback connection");
    let initialize = attempts[0].requests_by_method("initialize");
    assert_eq!(initialize[0]["params"]["protocolVersion"], 2);
    connection.close().await;
}

#[tokio::test]
async fn explicit_v1_never_probes_v2() {
    let fake = OneFake::new(v1_script());
    let mut config = AgentManagerConfig::default();
    config.agents.insert("v1-agent".into(), AgentProcessConfig::new("unused"));
    config.protocols.insert("v1-agent".into(), ProtocolPreference::V1);
    config.fake_transports.insert("v1-agent".into(), Arc::new(fake.clone()));
    let (events, _rx) = mpsc::unbounded_channel();
    let manager = AgentManager::new(config, Arc::new(DenyAllHandler), events);

    let connection = manager.connection("v1-agent").await.expect("v1 connection");
    connection.wait_ready().await.expect("v1 handshake succeeds");
    assert_eq!(
        manager.negotiated_protocol_version("v1-agent"),
        Some(ee_agent_protocol::ProtocolVersion::V1)
    );
    let attempts = fake.handles();
    assert_eq!(attempts.len(), 1, "explicit v1 must not probe v2");
    assert_eq!(attempts[0].requests_by_method("initialize")[0]["params"]["protocolVersion"], 1);
    connection.close().await;
}
