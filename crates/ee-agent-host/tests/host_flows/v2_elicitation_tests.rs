//! Host-flow tests for ACP v2 elicitation.
use super::v2_flows::{spawn_host_v2, v2_base_script};
use super::*;

#[derive(Debug, Clone)]
struct DelayedUrlHandler {
    seen: Arc<Mutex<Vec<ClientRequest>>>,
    delay: Duration,
}

impl DelayedUrlHandler {
    fn new(delay: Duration) -> Self {
        Self { seen: Arc::new(Mutex::new(Vec::new())), delay }
    }
}

impl ClientRequestHandler for DelayedUrlHandler {
    fn capabilities(&self) -> HandlerCapabilities {
        HandlerCapabilities { elicitation_url: true, ..HandlerCapabilities::none() }
    }

    fn handle(
        &self,
        request: ClientRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ClientRequestResult> + Send + '_>> {
        Box::pin(async move {
            self.seen.lock().expect("delayed url handler poisoned").push(request.clone());
            match request {
                ClientRequest::CreateElicitation(_) => {
                    tokio::time::sleep(self.delay).await;
                    Ok(ClientRequestResponse::CreateElicitation(CreateElicitationResponse::new(
                        ElicitationAction::Accept(ElicitationAcceptAction::new()),
                    )))
                }
                other => {
                    Err(AgentError::HandlerError(format!("unhandled request {}", other.method())))
                }
            }
        })
    }
}

#[derive(Debug, Clone)]
struct DelayedFormHandler {
    seen: Arc<Mutex<Vec<ClientRequest>>>,
    delay: Duration,
}

impl DelayedFormHandler {
    fn new(delay: Duration) -> Self {
        Self { seen: Arc::new(Mutex::new(Vec::new())), delay }
    }
}

impl ClientRequestHandler for DelayedFormHandler {
    fn capabilities(&self) -> HandlerCapabilities {
        HandlerCapabilities { elicitation_form: true, ..HandlerCapabilities::none() }
    }

    fn handle(
        &self,
        request: ClientRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ClientRequestResult> + Send + '_>> {
        Box::pin(async move {
            self.seen.lock().expect("delayed form handler poisoned").push(request.clone());
            tokio::time::sleep(self.delay).await;
            Ok(ClientRequestResponse::CreateElicitation(CreateElicitationResponse::new(
                ElicitationAction::Decline,
            )))
        })
    }
}

fn v2_idle(session_id: &str) -> Value {
    wire::session_update(
        session_id,
        json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }),
    )
}

async fn initialize_capabilities(capabilities: HandlerCapabilities) -> Value {
    let script = FakeAgentScript::new().wait_for("initialize").respond(json!({
        "protocolVersion": 2,
        "info": { "name": "fake-agent-v2", "version": "1.0.0" },
        "capabilities": { "session": {} },
        "authMethods": [],
    }));
    let handler = Arc::new(RecordingHandler::new(capabilities));
    let (fake, host) = spawn_host_v2(script, handler).await;
    host.connection.wait_ready().await.expect("v2 handshake succeeds");
    let initialize = fake.requests_by_method("initialize").pop().expect("initialize sent");
    host.close().await;
    fake.join(TEST_TIMEOUT).await;
    initialize["params"]["capabilities"].clone()
}

#[tokio::test]
async fn v2_initialize_advertises_exact_elicitation_modes() {
    let form = initialize_capabilities(HandlerCapabilities {
        elicitation_form: true,
        ..HandlerCapabilities::none()
    })
    .await;
    assert_eq!(form.get("elicitation"), Some(&json!({ "form": {} })));

    let url = initialize_capabilities(HandlerCapabilities {
        elicitation_url: true,
        ..HandlerCapabilities::none()
    })
    .await;
    assert_eq!(url.get("elicitation"), Some(&json!({ "url": {} })));

    let none = initialize_capabilities(HandlerCapabilities::none()).await;
    assert!(none.get("elicitation").is_none(), "no capability advertises nothing");
}

#[tokio::test]
async fn v2_form_elicitation_routes_to_handler_and_returns_v2_response() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(wire::elicitation_form(
            "s1",
            json!({
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"]
            }),
            "fill the form",
        ))
        .emit(v2_idle("s1"));
    let handler = ScriptedHandler::new(HandlerCapabilities {
        elicitation_form: true,
        ..HandlerCapabilities::none()
    });
    let (fake, host) = spawn_host_v2(script, Arc::new(handler.clone())).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    let prompt_thread = thread.clone();
    let prompt = tokio::spawn(async move {
        prompt_thread.send_prompt(vec![ContentBlock::Text(TextContent::new("go"))]).await
    });

    let response = await_response(&fake, 108).await;
    assert_eq!(response["result"]["action"], "accept", "response: {response}");
    assert_eq!(response["result"]["content"]["name"], "ed");
    let seen = handler.seen();
    assert_eq!(seen.len(), 1);
    let ClientRequest::CreateElicitation(request) = &seen[0] else {
        panic!("expected elicitation request, got {:?}", seen[0]);
    };
    let ee_agent_protocol::ElicitationMode::Form(form) = &request.mode else {
        panic!("expected form mode");
    };
    assert_eq!(request.message, "fill the form");
    assert!(form.requested_schema.properties.contains_key("name"));
    prompt.await.expect("prompt task joins").expect("turn completes");

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn v2_url_elicitation_completion_is_connection_scoped_and_idempotent() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(wire::elicitation_url("s1", "el-1", "https://example.com/authorize", "authorize"))
        .emit(wire::elicitation_complete("el-1"))
        .emit(wire::elicitation_complete("el-1"))
        .emit(wire::elicitation_complete("el-stale"))
        .emit(v2_idle("s1"));
    let handler = Arc::new(DelayedUrlHandler::new(Duration::from_millis(100)));
    let (fake, mut host) = spawn_host_v2(script, handler).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    let prompt_thread = thread.clone();
    let prompt = tokio::spawn(async move {
        prompt_thread.send_prompt(vec![ContentBlock::Text(TextContent::new("go"))]).await
    });

    let mut completions = Vec::new();
    let mut saw_turn_completed = false;
    while !saw_turn_completed {
        match next_event(&mut host.events).await {
            AgentEvent::ElicitationCompleted { agent_id, session_id, elicitation_id } => {
                assert_eq!(agent_id, "fake");
                assert_eq!(session_id.as_ref().map(|id| id.0.as_ref()), Some("s1"));
                completions.push(elicitation_id.0.to_string());
            }
            AgentEvent::TurnCompleted { .. } => {
                saw_turn_completed = true;
            }
            _ => {}
        }
    }
    assert_eq!(completions, vec![String::from("el-1")]);
    prompt.await.expect("prompt task joins").expect("turn completes");

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn v2_unadvertised_elicitation_modes_follow_spec_error_codes() {
    // No elicitation capability: -32601 method not found.
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(wire::elicitation_form("s1", json!({ "type": "object", "properties": {} }), "fill"))
        .emit(v2_idle("s1"));
    let handler = RecordingHandler::new(HandlerCapabilities::none());
    let (fake, host) = spawn_host_v2(script, Arc::new(handler.clone())).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();
    let prompt_thread = thread.clone();
    let prompt = tokio::spawn(async move {
        prompt_thread.send_prompt(vec![ContentBlock::Text(TextContent::new("go"))]).await
    });
    assert_method_not_found(&await_response(&fake, 108).await);
    assert!(handler.seen().is_empty());
    prompt.await.expect("prompt task joins").expect("turn completes");
    host.close().await;
    fake.join(TEST_TIMEOUT).await;

    // Advertised form only, agent requests URL: -32602 invalid params.
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(wire::elicitation_url("s1", "el-1", "https://example.com/authorize", "open"))
        .emit(v2_idle("s1"));
    let handler = RecordingHandler::new(HandlerCapabilities {
        elicitation_form: true,
        ..HandlerCapabilities::none()
    });
    let (fake, host) = spawn_host_v2(script, Arc::new(handler.clone())).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();
    let prompt_thread = thread.clone();
    let prompt = tokio::spawn(async move {
        prompt_thread.send_prompt(vec![ContentBlock::Text(TextContent::new("go"))]).await
    });
    assert_invalid_params(&await_response(&fake, 109).await);
    assert!(handler.seen().is_empty());
    prompt.await.expect("prompt task joins").expect("turn completes");
    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn v2_invalid_form_schema_is_rejected_with_invalid_params() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(wire::elicitation_form(
            "s1",
            json!({ "type": "object", "properties": {}, "required": ["ghost"] }),
            "fill",
        ))
        .emit(v2_idle("s1"));
    let handler = RecordingHandler::new(HandlerCapabilities {
        elicitation_form: true,
        ..HandlerCapabilities::none()
    });
    let (fake, host) = spawn_host_v2(script, Arc::new(handler.clone())).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();
    let prompt_thread = thread.clone();
    let prompt = tokio::spawn(async move {
        prompt_thread.send_prompt(vec![ContentBlock::Text(TextContent::new("go"))]).await
    });

    assert_invalid_params(&await_response(&fake, 108).await);
    assert!(handler.seen().is_empty(), "invalid schema must not reach the handler");
    prompt.await.expect("prompt task joins").expect("turn completes");

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn v2_pending_elicitation_is_cancelled_by_cancel_request() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(wire::elicitation_form("s1", json!({ "type": "object", "properties": {} }), "fill"))
        .delay(50)
        .emit(cancel_request(108))
        .emit(v2_idle("s1"));
    let handler = Arc::new(DelayedFormHandler::new(Duration::from_secs(1)));
    let (fake, host) = spawn_host_v2(script, handler).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();
    let prompt_thread = thread.clone();
    let prompt = tokio::spawn(async move {
        prompt_thread.send_prompt(vec![ContentBlock::Text(TextContent::new("go"))]).await
    });

    let response = await_response(&fake, 108).await;
    assert_eq!(response["result"]["action"], "cancel", "response: {response}");
    prompt.await.expect("prompt task joins").expect("turn completes");

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}
