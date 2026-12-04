use serde_json::{Value, json};

use super::*;

fn initialize_response() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "protocolVersion": protocol::PROTOCOL_VERSION,
            "serverInfo": { "name": "ee-agent-remote", "version": "0.1" },
            "capabilities": { "steering": false, "queueing": false },
            "permissionMode": "ask"
        }
    })
}

#[test]
fn handshake_sequence_is_ordered() {
    let mut model = AppModel::new();
    model.on_open();
    let outbound = model.drain_outbound();
    assert_eq!(outbound[0]["method"], protocol::INITIALIZE);

    model.apply_frame(&initialize_response());
    let outbound = model.drain_outbound();
    assert_eq!(outbound[0]["method"], protocol::INITIALIZED);
    assert_eq!(outbound[1]["method"], protocol::SESSION_LIST);
    assert_eq!(model.connection, ConnectionState::Connected);
    assert_eq!(model.view().server_info.as_deref(), Some("ee-agent-remote v0.1"));
    assert!(model.view().is_connected);
}

#[test]
fn streaming_updates_render_in_order() {
    let mut model = AppModel::new();
    model.selected = Some(String::from("s-1"));
    model.apply_frame(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s-1",
            "cursor": 1,
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "messageId": "m-1",
                "content": { "type": "text", "text": "hello" }
            }
        }
    }));
    model.apply_frame(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s-1",
            "cursor": 2,
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "messageId": "m-1",
                "content": { "type": "text", "text": " world" }
            }
        }
    }));
    let view = model.view();
    assert_eq!(view.lines, vec![ViewLine::Assistant(String::from("hello world"))]);
    assert_eq!(model.cursor, 2);
}

#[test]
fn final_response_summary_stays_out_of_the_chat_transcript() {
    let mut model = AppModel::new();
    model.selected = Some(String::from("s-1"));
    for (cursor, message_id, text) in [
        (1, "m-1", "answer"),
        (
            2,
            "ee-final-response-1",
            "planned tasks: 1, completed: 0; no files changed; completion: unverified",
        ),
    ] {
        model.apply_frame(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-1",
                "cursor": cursor,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": message_id,
                    "content": { "type": "text", "text": text }
                }
            }
        }));
    }
    assert_eq!(
        model.view().lines,
        vec![ViewLine::Assistant(String::from("answer"))],
        "the evidence-derived summary is diagnostics, never chat prose"
    );
    assert_eq!(model.transcript.len(), 1);
    assert_eq!(model.cursor, 2);
}

#[test]
fn notifications_for_other_sessions_do_not_leak() {
    let mut model = AppModel::new();
    model.selected = Some(String::from("s-1"));
    model.apply_frame(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s-2",
            "cursor": 9,
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "other" }
            }
        }
    }));
    assert!(model.view().lines.is_empty());
}

#[test]
fn approvals_are_answerable_and_removed() {
    let mut model = AppModel::new();
    model.selected = Some(String::from("s-1"));
    model.apply_frame(&json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "permission/requestApproval",
        "params": {
            "requestId": 7,
            "sessionId": "s-1",
            "summary": "write file",
            "toolCall": { "toolCallId": "c-1", "title": "write" },
            "options": [
                { "optionId": "allow_once", "name": "Allow", "kind": "allow_once" },
                { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" }
            ],
            "expiresInMs": 1000
        }
    }));
    let view = model.view();
    assert_eq!(view.approvals.len(), 1);
    assert_eq!(view.approvals[0].options[0].decision, "allow");
    assert_eq!(view.approvals[0].options[1].decision, "deny");
    model.answer_approval(7, 0);
    let outbound = model.drain_outbound();
    assert_eq!(outbound[0]["id"], 3);
    assert_eq!(outbound[0]["result"]["decision"], "allow");
    assert!(model.view().approvals.is_empty());
}

#[test]
fn reconnect_clears_and_replays() {
    let mut model = AppModel::new();
    model.on_open();
    model.apply_frame(&initialize_response());
    let _ = model.drain_outbound();
    model.apply_frame(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s-1",
            "cursor": 5,
            "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "old" } }
        }
    }));
    model.selected = Some(String::from("s-1"));
    model.cursor = 5;
    model.on_close("network");
    model.on_open();
    assert!(model.transcript.is_empty());
    assert_eq!(model.cursor, 0);
    let _ = model.drain_outbound();
    model.apply_frame(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s-1",
            "cursor": 6,
            "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "new" } }
        }
    }));
    assert_eq!(model.view().lines, vec![ViewLine::Assistant(String::from("new"))]);
}

#[test]
fn transcript_and_view_are_capped() {
    let mut model = AppModel::new();
    model.selected = Some(String::from("s-1"));
    for index in 0..(MAX_VIEW_LINES + 50) {
        model.transcript.push(TranscriptItem::Notice(format!("line {index}")));
    }
    let view = model.view();
    assert_eq!(view.lines.len(), MAX_VIEW_LINES);
    assert_eq!(view.lines.last(), Some(&ViewLine::Notice(format!("line {}", MAX_VIEW_LINES + 49))));
}

#[test]
fn long_chunks_are_truncated_without_splitting_characters() {
    let mut existing = String::from("é");
    append_capped(&mut existing, &"x".repeat(MAX_TEXT_CHARS * 2));
    assert!(existing.chars().count() <= MAX_TEXT_CHARS + 1);
}

#[test]
fn errors_are_surfaced_not_swallowed() {
    let mut model = AppModel::new();
    model.on_open();
    model.apply_frame(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "error": { "code": -32001, "message": "outbound queue is full" }
    }));
    assert!(matches!(model.connection, ConnectionState::Failed(_)));
    assert!(model.view().connection.contains("-32001"));
}

#[test]
fn close_session_switches_to_remaining_session() {
    let mut model = AppModel::new();
    model.connection = ConnectionState::Connected;
    model.sessions = vec![
        protocol::SessionEntry {
            session_id: "s-1".into(),
            agent_id: "a".into(),
            cwd: Some("/work".into()),
            title: Some("First".into()),
            turn_running: false,
        },
        protocol::SessionEntry {
            session_id: "s-2".into(),
            agent_id: "a".into(),
            cwd: None,
            title: None,
            turn_running: false,
        },
    ];
    model.selected = Some("s-1".into());
    model.close_session("s-1");
    let outbound = model.drain_outbound();
    assert_eq!(outbound[0]["method"], protocol::SESSION_CLOSE);
    let close_id = outbound[0]["id"].as_u64().expect("close id");
    model.apply_frame(&json!({
        "jsonrpc": "2.0",
        "id": close_id,
        "result": { "closed": true }
    }));
    assert_eq!(model.selected.as_deref(), Some("s-2"));
    assert_eq!(model.sessions.len(), 1);
    let replay = model.drain_outbound();
    assert_eq!(replay[0]["method"], protocol::HISTORY_TAIL);
    assert_eq!(replay[0]["params"]["sessionId"], "s-2");
}

#[test]
fn session_new_and_mode_model_switches_update_view() {
    let mut model = AppModel::new();
    model.connection = ConnectionState::Connected;
    model.new_session();
    let outbound = model.drain_outbound();
    let new_id = outbound[0]["id"].as_u64().expect("new id");
    model.apply_frame(&json!({
        "jsonrpc": "2.0",
        "id": new_id,
        "result": {
            "sessionId": "s-9",
            "agentId": "ee",
            "modes": {
                "currentModeId": "ask",
                "availableModes": [
                    { "id": "ask", "name": "Ask" },
                    { "id": "code", "name": "Code" }
                ]
            },
            "configOptions": [
                {
                    "id": "model",
                    "category": "model",
                    "currentValue": "gpt-5",
                    "options": [
                        { "value": "gpt-5", "name": "GPT-5" },
                        { "value": "claude", "name": "Claude" }
                    ]
                }
            ]
        }
    }));
    let _ = model.drain_outbound();
    let view = model.view();
    assert_eq!(view.current_mode.as_deref(), Some("ask"));
    assert_eq!(view.available_modes.len(), 2);
    assert_eq!(view.current_model.as_deref(), Some("gpt-5"));
    assert_eq!(view.available_models.len(), 2);

    model.set_mode("code");
    let set_mode = model.drain_outbound();
    assert_eq!(set_mode[0]["method"], protocol::SESSION_SET_MODE);
    model.apply_frame(&json!({
        "jsonrpc": "2.0",
        "id": set_mode[0]["id"],
        "result": { "applied": true }
    }));
    assert_eq!(model.view().current_mode.as_deref(), Some("code"));

    model.set_model("claude");
    let set_model = model.drain_outbound();
    assert_eq!(set_model[0]["method"], protocol::SESSION_SET_MODEL);
    model.apply_frame(&json!({
        "jsonrpc": "2.0",
        "id": set_model[0]["id"],
        "result": { "applied": true }
    }));
    assert_eq!(model.view().current_model.as_deref(), Some("claude"));
}

#[test]
fn structured_plan_items_track_completion_status() {
    let mut model = AppModel::new();
    model.selected = Some("s-1".into());
    model.apply_frame(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s-1",
            "cursor": 1,
            "update": {
                "sessionUpdate": "plan",
                "entries": [
                    { "content": "Inspect", "status": "completed" },
                    { "content": "Build", "status": "in_progress" }
                ]
            }
        }
    }));
    let view = model.view();
    assert_eq!(view.plan, vec!["Inspect", "Build"]);
    assert_eq!(view.plan_items.len(), 2);
    assert!(view.plan_items[0].completed);
    assert!(!view.plan_items[1].completed);
}
