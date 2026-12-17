//! Host-flow tests for ACP v2 transcript updates.
use super::v2_flows::{spawn_host_v2, v2_base_script, v2_session_update};
use super::*;
use ee_agent_protocol::MessageId;

// ── Phase 2 gap closure: whole-message + terminal transcript fallback ─────

/// A v2 whole `agent_message` (no chunk streaming) reaches the transcript as
/// one authoritative `MessageSynced` replacement: the reducer stores one
/// message and the UI can render the complete block list without duplicating
/// already-streamed text.
#[tokio::test]
async fn v2_whole_agent_message_renders_as_same_id_chunks() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(v2_session_update(
            "s1",
            json!({
                "sessionUpdate": "agent_message",
                "messageId": "m-final",
                "content": [
                    { "type": "text", "text": "first part" },
                    { "type": "text", "text": ". second part" },
                ],
            }),
        ))
        .emit(v2_session_update(
            "s1",
            json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }),
        ));
    let (fake, mut host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    let prompt_thread = thread.clone();
    let prompt = tokio::spawn(async move {
        prompt_thread.send_prompt(vec![ContentBlock::Text(TextContent::new("hi"))]).await
    });
    await_request_count(&fake, "session/prompt", 1).await;

    let mut texts = Vec::new();
    loop {
        match next_event(&mut host.events).await {
            AgentEvent::SessionUpdate { session_id, update } => {
                assert_eq!(session_id, SessionId::new("s1"));
                if let ee_agent_protocol::SessionUpdate::AgentMessageChunk(chunk) = *update {
                    assert_eq!(chunk.message_id, Some(MessageId::new("m-final")));
                    let ee_agent_protocol::ContentBlock::Text(text) = &chunk.content else {
                        panic!("expected text block");
                    };
                    texts.push(text.text.clone());
                }
            }
            AgentEvent::MessageSynced { kind, message_id, blocks, .. } => {
                assert_eq!(kind, ee_agent_host::MessageKind::Assistant);
                assert_eq!(message_id, "m-final");
                for block in blocks.unwrap_or_default() {
                    let ee_agent_protocol::ContentBlock::Text(text) = block else {
                        panic!("expected text block");
                    };
                    texts.push(text.text);
                }
            }
            AgentEvent::TurnCompleted { .. } => break,
            AgentEvent::TurnStarted { .. }
            | AgentEvent::ThreadCreated { .. }
            | AgentEvent::ConnectionStateChanged { .. }
            | AgentEvent::TurnEvidenceUpdated { .. } => continue,
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert_eq!(texts, vec!["first part", ". second part"], "all blocks surface");
    let _ = prompt.await.expect("prompt task").expect("turn completes");

    // The reduced state holds ONE merged message, not two chunks.
    let snapshot = thread.snapshot();
    let merged = snapshot
        .messages
        .iter()
        .filter(|message| message.message_id.as_deref() == Some("m-final"))
        .collect::<Vec<_>>();
    assert_eq!(merged.len(), 1, "same-id chunks merge in the reducer");
    assert_eq!(merged[0].blocks.len(), 2);

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// Whole-message upserts REPLACE (or clear with `null`/`[]`) the content
/// stored for their `messageId`; chunks always append (v2 upsert semantics).
#[tokio::test]
async fn v2_whole_messages_replace_and_clear_by_id() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(v2_session_update(
            "s1",
            json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "m-1",
                "content": { "type": "text", "text": "part one" },
            }),
        ))
        .emit(v2_session_update(
            "s1",
            json!({
                "sessionUpdate": "agent_message",
                "messageId": "m-1",
                "content": [{ "type": "text", "text": "replacement" }],
            }),
        ))
        .emit(v2_session_update(
            "s1",
            json!({
                "sessionUpdate": "agent_message",
                "messageId": "m-1",
                "content": [],
            }),
        ))
        .emit(v2_session_update(
            "s1",
            json!({
                "sessionUpdate": "agent_thought",
                "messageId": "m-2",
                "content": [{ "type": "text", "text": "the idea" }],
            }),
        ))
        .emit(v2_session_update(
            "s1",
            json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }),
        ));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    thread
        .send_prompt(vec![ContentBlock::Text(TextContent::new("hi"))])
        .await
        .expect("turn completes");

    let snapshot = thread.snapshot();
    // The whole `agent_message` replaced the chunk-accumulated content, then
    // `content: []` cleared the message entirely.
    assert!(
        snapshot.messages.iter().all(|message| message.message_id.as_deref() != Some("m-1")),
        "cleared message must be gone: {:?}",
        snapshot.messages
    );
    let thought = snapshot
        .messages
        .iter()
        .find(|message| message.message_id.as_deref() == Some("m-2"))
        .expect("thought message retained");
    assert_eq!(thought.kind, ee_agent_host::MessageKind::Thought);
    assert_eq!(thought.blocks.len(), 1);
    let ee_agent_protocol::ContentBlock::Text(text) = &thought.blocks[0] else {
        panic!("expected text block");
    };
    assert_eq!(text.text, "the idea");

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// The v2 `user_message` echo of the host's own prompt must not duplicate the
/// transcript (the host renders the submitted prompt optimistically).
#[tokio::test]
async fn v2_user_message_echo_does_not_duplicate_transcript() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(v2_session_update(
            "s1",
            json!({
                "sessionUpdate": "user_message",
                "messageId": "msg_user-1",
                "content": [{ "type": "text", "text": "hi" }],
            }),
        ))
        .emit(v2_session_update(
            "s1",
            json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }),
        ));
    let (fake, mut host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    let prompt_thread = thread.clone();
    let prompt = tokio::spawn(async move {
        prompt_thread.send_prompt(vec![ContentBlock::Text(TextContent::new("hi"))]).await
    });
    await_request_count(&fake, "session/prompt", 1).await;

    loop {
        match next_event(&mut host.events).await {
            AgentEvent::TurnCompleted { .. } => break,
            AgentEvent::SessionUpdate { .. } => {
                panic!("the user_message echo must not surface as a session update")
            }
            AgentEvent::TurnStarted { .. }
            | AgentEvent::ThreadCreated { .. }
            | AgentEvent::ConnectionStateChanged { .. }
            | AgentEvent::MessageSynced { .. }
            | AgentEvent::TurnEvidenceUpdated { .. } => continue,
            other => panic!("unexpected event: {other:?}"),
        }
    }
    let _ = prompt.await.expect("prompt task").expect("turn completes");
    // Only the optimistic user message exists in state.
    let snapshot = thread.snapshot();
    let user_messages = snapshot
        .messages
        .iter()
        .filter(|message| message.kind == ee_agent_host::MessageKind::User)
        .count();
    assert_eq!(user_messages, 1, "no duplicate user line");

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// Agent-owned terminal output takes the sanitized transcript fallback:
/// decoded, printable output lines render as same-id agent chunks under a
/// per-terminal message id (no terminal pane needed).
#[tokio::test]
async fn v2_terminal_output_renders_sanitized_transcript_fallback() {
    use base64::Engine as _;
    let encoded =
        base64::engine::general_purpose::STANDARD.encode("cargo test\r\n\u{1b}[32mok\u{1b}[0m\n");
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(v2_session_update(
            "s1",
            json!({
                "sessionUpdate": "terminal_output_chunk",
                "terminalId": "term-1",
                "data": encoded,
            }),
        ))
        .emit(v2_session_update(
            "s1",
            json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }),
        ));
    let (fake, mut host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    let prompt_thread = thread.clone();
    let prompt = tokio::spawn(async move {
        prompt_thread.send_prompt(vec![ContentBlock::Text(TextContent::new("hi"))]).await
    });
    await_request_count(&fake, "session/prompt", 1).await;

    let mut rendered = None;
    loop {
        match next_event(&mut host.events).await {
            AgentEvent::SessionUpdate { session_id, update } => {
                assert_eq!(session_id, SessionId::new("s1"));
                if let ee_agent_protocol::SessionUpdate::AgentMessageChunk(chunk) = *update {
                    assert_eq!(chunk.message_id, Some(MessageId::new("terminal-term-1")));
                    let ee_agent_protocol::ContentBlock::Text(text) = &chunk.content else {
                        panic!("expected text block");
                    };
                    rendered = Some(text.text.clone());
                }
            }
            AgentEvent::TurnCompleted { .. } => break,
            AgentEvent::TurnStarted { .. }
            | AgentEvent::ThreadCreated { .. }
            | AgentEvent::ConnectionStateChanged { .. }
            | AgentEvent::TurnEvidenceUpdated { .. } => continue,
            other => panic!("unexpected event: {other:?}"),
        }
    }
    let _ = prompt.await.expect("prompt task").expect("turn completes");
    let rendered = rendered.expect("terminal output must render in the transcript");
    assert!(
        rendered.contains("cargo test") && rendered.contains("ok"),
        "printable output survives: {rendered:?}"
    );
    assert!(!rendered.contains('\u{1b}'), "ANSI escape noise is stripped: {rendered:?}");

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// Streamed `tool_call_content_chunk` items append to the reduced tool call
/// and surface as one cumulative content update.
#[tokio::test]
async fn v2_tool_call_content_chunk_appends_to_the_reduced_tool_call() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(v2_session_update(
            "s1",
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc-1",
                "title": "Edit file",
                "content": [{ "type": "content", "content": { "type": "text", "text": "first" } }],
            }),
        ))
        .emit(v2_session_update(
            "s1",
            json!({
                "sessionUpdate": "tool_call_content_chunk",
                "toolCallId": "tc-1",
                "content": { "type": "content", "content": { "type": "text", "text": " second" } },
            }),
        ))
        .emit(v2_session_update(
            "s1",
            json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }),
        ));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    thread
        .send_prompt(vec![ContentBlock::Text(TextContent::new("hi"))])
        .await
        .expect("turn completes");
    let snapshot = thread.snapshot();
    let tool_call = snapshot.tool_calls.get("tc-1").expect("tool call reduced");
    assert_eq!(tool_call.content.len(), 2, "streamed content appends, never replaces");
    let ee_agent_protocol::ToolCallContent::Content(content) = &tool_call.content[1] else {
        panic!("expected content item");
    };
    let ee_agent_protocol::ContentBlock::Text(text) = &content.content else {
        panic!("expected text block");
    };
    assert_eq!(text.text, " second");

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// A v2 tool call may be created by a title-less `tool_call_update`; the host
/// injects a deterministic placeholder instead of rejecting the update.
#[tokio::test]
async fn v2_titleless_initial_tool_call_update_is_accepted() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(v2_session_update(
            "s1",
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc-new",
                "status": "in_progress",
            }),
        ))
        .emit(v2_session_update(
            "s1",
            json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }),
        ));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    thread
        .send_prompt(vec![ContentBlock::Text(TextContent::new("hi"))])
        .await
        .expect("turn completes");
    let snapshot = thread.snapshot();
    let tool_call = snapshot.tool_calls.get("tc-new").expect("title-less tool call created");
    assert_eq!(tool_call.title, "Tool call");
    assert_eq!(tool_call.status, ee_agent_protocol::ToolCallStatus::InProgress);

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// A v2 terminal output snapshot replaces the per-terminal transcript entry.
#[tokio::test]
async fn v2_terminal_update_replaces_output_snapshot() {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode("$ ls\nfile.txt\n");
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(v2_session_update(
            "s1",
            json!({
                "sessionUpdate": "terminal_update",
                "terminalId": "term-1",
                "output": { "data": encoded },
            }),
        ))
        .emit(v2_session_update(
            "s1",
            json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }),
        ));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    thread
        .send_prompt(vec![ContentBlock::Text(TextContent::new("hi"))])
        .await
        .expect("turn completes");
    let snapshot = thread.snapshot();
    let terminal = snapshot
        .messages
        .iter()
        .find(|message| message.message_id.as_deref() == Some("terminal-term-1"))
        .expect("terminal snapshot surfaced");
    let ee_agent_protocol::ContentBlock::Text(text) = &terminal.blocks[0] else {
        panic!("expected text block");
    };
    assert!(text.text.contains("file.txt"), "snapshot text carried: {}", text.text);

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// End-turn usage rides the v2 idle state update into the v1-shaped
/// `PromptResponse`.
#[tokio::test]
async fn v2_idle_usage_reaches_the_prompt_response() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(v2_session_update(
            "s1",
            json!({
                "sessionUpdate": "state_update",
                "state": "idle",
                "stopReason": "end_turn",
                "usage": {
                    "totalTokens": 120,
                    "inputTokens": 80,
                    "outputTokens": 40,
                },
            }),
        ));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    let response = thread
        .send_prompt(vec![ContentBlock::Text(TextContent::new("hi"))])
        .await
        .expect("turn completes");
    let usage = response.usage.expect("usage carried");
    assert_eq!(usage.total_tokens, 120);
    assert_eq!(usage.input_tokens, 80);
    assert_eq!(usage.output_tokens, 40);

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// A recoverable pause carried in the v2 idle `_meta` surfaces as the same
/// structured RPC error the v1 path uses.
#[tokio::test]
async fn v2_idle_recoverable_metadata_pauses_the_turn() {
    let script = v2_base_script()
        .wait_for("session/prompt")
        .respond(json!({ "messageId": "msg_user-1" }))
        .emit(v2_session_update(
            "s1",
            json!({
                "sessionUpdate": "state_update",
                "state": "idle",
                "stopReason": "refusal",
                "_meta": {
                    "recoverable": {
                        "fault": "deadline",
                        "detail": "turn paused",
                        "safe_resume": true,
                        "completed_tool_calls": 1,
                        "resumed_count": 0,
                    },
                },
            }),
        ));
    let (fake, host) = spawn_host_v2(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread =
        connection.new_session(vec![PathBuf::from("/work")], Vec::new(), None).await.unwrap();

    let error = thread
        .send_prompt(vec![ContentBlock::Text(TextContent::new("hi"))])
        .await
        .expect_err("recoverable pause is not success");
    let AgentError::Rpc(rpc) = error else {
        panic!("expected structured recoverable error, got {error:?}");
    };
    assert!(
        rpc.data
            .as_ref()
            .and_then(|data| data.get("recoverable"))
            .is_some_and(|recoverable| recoverable["fault"] == "deadline"),
        "recoverable payload carried: {:?}",
        rpc.data
    );

    host.close().await;
    fake.join(TEST_TIMEOUT).await;
}
