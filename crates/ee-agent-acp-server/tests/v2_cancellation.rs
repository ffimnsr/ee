//! End-to-end ACP v2 request-cancellation flows over the in-memory transport.
//!
//! Covers both directions of `$/cancel_request`: the agent sends it when
//! `session/cancel` abandons a pending agent → client request, and the server
//! honours it for deferred client → agent work while ignoring unknown or
//! already-answered ids.

#[allow(dead_code)]
mod common;

use ee_agent_protocol::RawJsonRpcMessage;
use serde_json::{Value, json};

use common::{
    FakeProvider, PromptBehavior, notification, prompt_params, raw_params_to_value, request,
    request_error, request_result, session_new_params, spawn_server,
};

fn v2_initialize_request() -> RawJsonRpcMessage {
    request(
        1,
        "initialize",
        json!({
            "protocolVersion": 2,
            "info": { "name": "test-client", "title": "Test Client", "version": "1.0.0" },
            "capabilities": { "elicitation": { "form": {} } },
        }),
    )
}

async fn v2_handshake_and_session(handle: &common::Harness) -> String {
    handle.send(v2_initialize_request());
    let result = request_result(handle.next_frame().await);
    assert_eq!(result["protocolVersion"], 2);

    handle.send(request(2, "session/new", session_new_params("/work")));
    let result = request_result(handle.next_frame().await);
    assert_eq!(result["sessionId"], "provider-session-1");
    "provider-session-1".to_string()
}

fn expect_v2_update(frame: RawJsonRpcMessage, session_id: &str) -> Value {
    let RawJsonRpcMessage::Notification(notification) = frame else {
        panic!("expected a v2 session/update notification, got {frame:?}");
    };
    assert_eq!(notification.method.as_ref(), "session/update");
    let params = raw_params_to_value(notification.params);
    assert_eq!(params["sessionId"], session_id);
    params["update"].clone()
}

fn cancel_request(id: i64) -> RawJsonRpcMessage {
    notification("$/cancel_request", json!({ "requestId": id }))
}

#[tokio::test(flavor = "current_thread")]
async fn session_cancel_emits_cancel_request_for_pending_elicitation_then_idle_cancelled() {
    let (provider, _log) = FakeProvider::new(&["provider-session-1"]);
    provider
        .set_prompt_behavior("provider-session-1", PromptBehavior::ElicitationFormAndAwaitCancel);
    let (handle, task) = spawn_server(provider).await;
    let session_id = v2_handshake_and_session(&handle).await;

    handle.send(request(5, "session/prompt", prompt_params(&session_id)));
    request_result(handle.next_frame().await); // v2 insertion ack

    // A `$/cancel_request` for the already-answered prompt request id must be
    // ignored (no second response, no error frame).
    handle.send(cancel_request(5));
    let user = expect_v2_update(handle.next_frame().await, &session_id);
    assert_eq!(user["sessionUpdate"], "user_message");
    let running = expect_v2_update(handle.next_frame().await, &session_id);
    assert_eq!(running["state"], "running");

    let blocked = expect_v2_update(handle.next_frame().await, &session_id);
    assert_eq!(blocked["state"], "requires_action");
    let RawJsonRpcMessage::Request(elicitation) = handle.next_frame().await else {
        panic!("expected the outbound elicitation/create request");
    };
    assert_eq!(elicitation.method.as_ref(), "elicitation/create");
    let elicitation_id = elicitation.id.clone();

    handle.send(notification("session/cancel", json!({ "sessionId": session_id })));

    let mut cancelled_request_id = None;
    let idle = loop {
        let frame = handle.next_frame().await;
        match frame {
            RawJsonRpcMessage::Notification(notification)
                if notification.method.as_ref() == "$/cancel_request" =>
            {
                let params = raw_params_to_value(notification.params);
                cancelled_request_id = Some(params["requestId"].clone());
            }
            RawJsonRpcMessage::Notification(_) => {
                let update = expect_v2_update(frame, &session_id);
                if update["sessionUpdate"] == "state_update" && update["state"] == "idle" {
                    break update;
                }
            }
            other => panic!("unexpected frame after session/cancel: {other:?}"),
        }
    };
    assert_eq!(
        cancelled_request_id,
        Some(serde_json::to_value(&elicitation_id).expect("request id serializes")),
        "session/cancel must cancel the pending agent → client request"
    );
    assert_eq!(idle["stopReason"], "cancelled");

    handle.shutdown(task).await;
}

#[tokio::test(flavor = "current_thread")]
async fn cancel_request_cancels_deferred_v2_resume_and_ignores_unknown_ids() {
    let (provider, log) = FakeProvider::new(&["provider-session-1"]);
    let provider = provider.with_load_delay(std::time::Duration::from_secs(5));
    let (handle, task) = spawn_server(provider).await;
    let session_id = v2_handshake_and_session(&handle).await;

    handle.send(request(
        3,
        "session/resume",
        json!({
            "sessionId": session_id,
            "cwd": "/work",
            "mcpServers": [],
            "replayFrom": { "type": "start" },
        }),
    ));
    common::wait_for_log(&log, |calls| calls.iter().any(|call| call.starts_with("load_session:")))
        .await;

    // Unknown request id: ignored with no response.
    handle.send(cancel_request(999));
    // The deferred resume request id: cancelled with -32800.
    handle.send(cancel_request(3));

    let error = request_error(handle.next_frame().await);
    assert_eq!(error.code, ee_agent_protocol::ErrorCode::RequestCancelled);
    assert!(handle.outbound().is_empty(), "exactly one response for the cancelled request");

    handle.shutdown(task).await;
}
