//! Host-flow tests for ACP v2 request cancellation (`$/cancel_request`).
use super::v2_flows::{spawn_host_v2, v2_base_script};
use super::*;

fn v2_permission_request(session_id: &str, id: i64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/request_permission",
        "params": {
            "sessionId": session_id,
            "title": "Run the setup script?",
            "subject": {
                "type": "tool_call",
                "toolCall": {
                    "toolCallId": "call_1",
                    "title": "Execute setup",
                    "kind": "execute",
                    "status": "pending",
                },
            },
            "options": [
                { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
            ],
        },
    })
}

/// `$/cancel_request` for a pending v2 `session/request_permission` dismisses
/// the prompt through the broker and answers with the `cancelled` outcome
/// instead of leaving the request hanging.
#[tokio::test]
async fn v2_pending_permission_is_cancelled_by_cancel_request() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .emit(v2_permission_request("s1", 55))
        .delay(50)
        .emit(cancel_request(55))
        .wait_for_response(55)
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(wire::session_update(
            "s1",
            json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }),
        ));
    let (fake, mut host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    let prompt_thread = thread.clone();
    let prompt = tokio::spawn(async move {
        prompt_thread.send_prompt(vec![ContentBlock::Text(TextContent::new("go"))]).await
    });

    let response = await_response(&fake, 55).await;
    assert_eq!(response["result"]["outcome"]["outcome"], "cancelled", "response: {response}");

    // The prompt was dismissed through `PermissionResolved`.
    let resolved = loop {
        match next_event(&mut host.events).await {
            AgentEvent::PermissionResolved { outcome, .. } => break outcome,
            _ => continue,
        }
    };
    assert_eq!(resolved, RequestPermissionOutcome::Cancelled);

    prompt.await.expect("prompt task joins").expect("turn completes");
    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}
