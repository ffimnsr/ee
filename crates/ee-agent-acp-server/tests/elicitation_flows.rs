//! Agent-side `elicitation/create` flows over v1 and v2 connections.

#[allow(dead_code)]
mod common;

use ee_agent_protocol::{Error as RpcError, RawJsonRpcMessage};
use serde_json::{Value, json};

use common::{
    FakeProvider, PromptBehavior, prompt_params, raw_params_to_value, request, request_result,
    session_new_params, spawn_server, wait_for_log,
};

fn v1_initialize(capabilities: Value) -> RawJsonRpcMessage {
    request(
        1,
        "initialize",
        json!({
            "protocolVersion": 1,
            "clientCapabilities": capabilities,
            "clientInfo": { "name": "test-client", "version": "1.0.0" },
        }),
    )
}

fn v2_initialize(capabilities: Value) -> RawJsonRpcMessage {
    request(
        1,
        "initialize",
        json!({
            "protocolVersion": 2,
            "info": { "name": "test-client", "title": "Test Client", "version": "1.0.0" },
            "capabilities": capabilities,
        }),
    )
}

fn respond_to(frame: &RawJsonRpcMessage, response: Result<Value, RpcError>) -> RawJsonRpcMessage {
    let RawJsonRpcMessage::Request(request) = frame else {
        panic!("expected a request frame, got {frame:?}");
    };
    RawJsonRpcMessage::response(request.id.clone(), response)
}

async fn await_elicitation_request(handle: &common::Harness) -> RawJsonRpcMessage {
    loop {
        let frame = handle.next_frame().await;
        match &frame {
            RawJsonRpcMessage::Request(request)
                if request.method.as_ref() == "elicitation/create" =>
            {
                return frame;
            }
            RawJsonRpcMessage::Request(request) => {
                panic!("unexpected client request on the wire: {}", request.method)
            }
            RawJsonRpcMessage::Response(_) | RawJsonRpcMessage::Notification(_) => {}
        }
    }
}

async fn await_idle_update(handle: &common::Harness) {
    loop {
        match handle.next_frame().await {
            RawJsonRpcMessage::Request(request) => {
                panic!(
                    "no client request may reach the wire while unadvertised: {}",
                    request.method
                )
            }
            RawJsonRpcMessage::Notification(notification) => {
                let params = raw_params_to_value(notification.params);
                if params["update"]["sessionUpdate"] == "state_update"
                    && params["update"]["state"] == "idle"
                {
                    return;
                }
            }
            RawJsonRpcMessage::Response(_) => {}
        }
    }
}

async fn new_session(handle: &common::Harness) {
    handle.send(request(2, "session/new", session_new_params("/work")));
    let result = request_result(handle.next_frame().await);
    assert_eq!(result["sessionId"], "provider-session-1");
}

#[tokio::test(flavor = "current_thread")]
async fn v2_form_elicitation_uses_v2_wire_and_returns_response() {
    let (provider, log) = FakeProvider::new(&["provider-session-1"]);
    provider.set_prompt_behavior("provider-session-1", PromptBehavior::ElicitationFormAndContinue);
    let (handle, task) = spawn_server(provider).await;
    handle.send(v2_initialize(json!({ "elicitation": { "form": {} } })));
    let result = request_result(handle.next_frame().await);
    assert_eq!(result["protocolVersion"], 2);
    new_session(&handle).await;

    handle.send(request(3, "session/prompt", prompt_params("provider-session-1")));
    let frame = await_elicitation_request(&handle).await;
    let RawJsonRpcMessage::Request(request) = &frame else { unreachable!("checked by helper") };
    let params = raw_params_to_value(request.params.clone());
    assert_eq!(params["mode"], "form");
    assert_eq!(params["sessionId"], "provider-session-1");
    assert_eq!(params["message"], "Please enter your name");
    assert_eq!(params["requestedSchema"]["properties"]["name"]["type"], "string");

    handle
        .send(respond_to(&frame, Ok(json!({ "action": "accept", "content": { "name": "Ada" } }))));
    let calls = wait_for_log(&log, |calls| {
        calls.iter().any(|call| call.starts_with("client:elicitation:ok:"))
    })
    .await;
    assert!(
        calls.iter().any(|call| call.contains("\"name\":\"Ada\"")),
        "v2 response content must reach the provider: {calls:?}"
    );

    handle.shutdown(task).await;
}

#[tokio::test(flavor = "current_thread")]
async fn v2_url_elicitation_uses_v2_wire_and_returns_response() {
    let (provider, log) = FakeProvider::new(&["provider-session-1"]);
    provider.set_prompt_behavior("provider-session-1", PromptBehavior::ElicitationUrlAndContinue);
    let (handle, task) = spawn_server(provider).await;
    handle.send(v2_initialize(json!({ "elicitation": { "url": {} } })));
    let result = request_result(handle.next_frame().await);
    assert_eq!(result["protocolVersion"], 2);
    new_session(&handle).await;

    handle.send(request(3, "session/prompt", prompt_params("provider-session-1")));
    let frame = await_elicitation_request(&handle).await;
    let RawJsonRpcMessage::Request(request) = &frame else { unreachable!("checked by helper") };
    let params = raw_params_to_value(request.params.clone());
    assert_eq!(params["mode"], "url");
    assert_eq!(params["sessionId"], "provider-session-1");
    assert_eq!(params["elicitationId"], "el-1");
    assert_eq!(params["url"], "https://example.com/authorize");

    handle.send(respond_to(&frame, Ok(json!({ "action": "accept" }))));
    let calls = wait_for_log(&log, |calls| {
        calls.iter().any(|call| call.starts_with("client:elicitation:ok:"))
    })
    .await;
    assert!(calls.iter().any(|call| call.contains("\"action\":\"accept\"")));

    handle.shutdown(task).await;
}

#[tokio::test(flavor = "current_thread")]
async fn v2_elicitation_mode_must_be_advertised_by_client() {
    let (provider, log) = FakeProvider::new(&["provider-session-1"]);
    provider.set_prompt_behavior("provider-session-1", PromptBehavior::ElicitationUrlAndContinue);
    let (handle, task) = spawn_server(provider).await;
    handle.send(v2_initialize(json!({ "elicitation": { "form": {} } })));
    let result = request_result(handle.next_frame().await);
    assert_eq!(result["protocolVersion"], 2);
    new_session(&handle).await;

    handle.send(request(3, "session/prompt", prompt_params("provider-session-1")));
    let calls = wait_for_log(&log, |calls| {
        calls.iter().any(|call| call.starts_with("client:elicitation:err:"))
    })
    .await;
    assert!(
        calls.iter().any(|call| call.contains("not advertised by the client")),
        "provider must see the capability error: {calls:?}"
    );
    await_idle_update(&handle).await;

    handle.shutdown(task).await;
}

#[tokio::test(flavor = "current_thread")]
async fn v1_elicitation_mode_must_be_advertised_by_client() {
    let (provider, log) = FakeProvider::new(&["provider-session-1"]);
    provider.set_prompt_behavior("provider-session-1", PromptBehavior::ElicitationFormAndContinue);
    let (handle, task) = spawn_server(provider).await;
    handle.send(v1_initialize(json!({})));
    let result = request_result(handle.next_frame().await);
    assert_eq!(result["protocolVersion"], 1);
    new_session(&handle).await;

    handle.send(request(3, "session/prompt", prompt_params("provider-session-1")));
    let calls = wait_for_log(&log, |calls| {
        calls.iter().any(|call| call.starts_with("client:elicitation:err:"))
    })
    .await;
    assert!(
        calls.iter().any(|call| call.contains("not advertised by the client")),
        "provider must see the capability error: {calls:?}"
    );
    loop {
        match handle.next_frame().await {
            RawJsonRpcMessage::Request(request) => {
                panic!("no client request may reach the wire: {}", request.method)
            }
            RawJsonRpcMessage::Notification(_) => {}
            RawJsonRpcMessage::Response(_) => break,
        }
    }

    handle.shutdown(task).await;
}

#[tokio::test(flavor = "current_thread")]
async fn v1_form_elicitation_still_uses_v1_wire() {
    let (provider, log) = FakeProvider::new(&["provider-session-1"]);
    provider.set_prompt_behavior("provider-session-1", PromptBehavior::ElicitationFormAndContinue);
    let (handle, task) = spawn_server(provider).await;
    handle.send(v1_initialize(json!({ "elicitation": { "form": {} } })));
    let result = request_result(handle.next_frame().await);
    assert_eq!(result["protocolVersion"], 1);
    new_session(&handle).await;

    handle.send(request(3, "session/prompt", prompt_params("provider-session-1")));
    let frame = await_elicitation_request(&handle).await;
    let RawJsonRpcMessage::Request(request) = &frame else { unreachable!("checked by helper") };
    let params = raw_params_to_value(request.params.clone());
    assert_eq!(params["mode"], "form");
    assert_eq!(params["sessionId"], "provider-session-1");
    assert_eq!(params["requestedSchema"]["properties"]["name"]["type"], "string");

    handle.send(respond_to(&frame, Ok(json!({ "action": "accept", "content": { "name": "ed" } }))));
    let calls = wait_for_log(&log, |calls| {
        calls.iter().any(|call| call.starts_with("client:elicitation:ok:"))
    })
    .await;
    assert!(calls.iter().any(|call| call.contains("\"name\":\"ed\"")));

    handle.shutdown(task).await;
}
