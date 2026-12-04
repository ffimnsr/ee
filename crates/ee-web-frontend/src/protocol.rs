//! Wire contract used by the web client.
//!
//! The backend registry is the source of truth; this module mirrors only the
//! envelopes and fields the UI needs. ACP `session/update` payloads stay as
//! `serde_json::Value` and are rendered defensively, so an unknown future
//! update variant cannot break the client.

use serde_json::{Value, json};

/// Remote protocol version this client speaks.
pub const PROTOCOL_VERSION: &str = "1.0";
/// `initialize` request.
pub const INITIALIZE: &str = "initialize";
/// `initialized` notification.
pub const INITIALIZED: &str = "initialized";
/// `session/list` request.
pub const SESSION_LIST: &str = "session/list";
/// `session/new` request.
pub const SESSION_NEW: &str = "session/new";
/// `session/close` request.
pub const SESSION_CLOSE: &str = "session/close";
/// `session/set_mode` request.
pub const SESSION_SET_MODE: &str = "session/set_mode";
/// `session/set-model` request.
pub const SESSION_SET_MODEL: &str = "session/set-model";
/// `turn/start` request.
pub const TURN_START: &str = "turn/start";
/// `turn/interrupt` request.
pub const TURN_INTERRUPT: &str = "turn/interrupt";
/// `permissions/respond` request.
pub const PERMISSIONS_RESPOND: &str = "permissions/respond";
/// `history/tail` request.
pub const HISTORY_TAIL: &str = "history/tail";
/// ACP update passthrough notification.
pub const SESSION_UPDATE: &str = "session/update";
/// Turn terminal notification.
pub const TURN_COMPLETED: &str = "turn/completed";
/// Connection/session status notification.
pub const STATUS_CHANGED: &str = "status/changed";
/// Server→client approval request.
pub const PERMISSION_REQUEST_APPROVAL: &str = "permission/requestApproval";
/// Assistant message-id namespace EE providers reserve for the
/// evidence-derived final-response summary appended at the end of a turn.
///
/// Mirrors `ee_agent_protocol::FINAL_RESPONSE_MESSAGE_ID_PREFIX`. The summary
/// is host diagnostics, not model prose, so clients must keep it out of the
/// chat transcript.
pub const FINAL_RESPONSE_MESSAGE_ID_PREFIX: &str = "ee-final-response-";

/// Builds a JSON-RPC request frame.
#[must_use]
pub fn request(id: u64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

/// Builds a JSON-RPC notification frame.
#[must_use]
pub fn notification(method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    })
}

/// Builds the response to a server→client approval request.
#[must_use]
pub fn approval_response(server_id: u64, decision: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": server_id,
        "result": { "decision": decision },
    })
}

/// One session row from `session/list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEntry {
    pub session_id: String,
    pub agent_id: String,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub turn_running: bool,
}

/// One selectable option (mode or model) advertised by the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectOption {
    pub id: String,
    pub label: String,
}

/// One plan entry with its completion status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanItem {
    pub content: String,
    pub status: String,
}

/// Parses `session/list` into UI rows.
#[must_use]
pub fn parse_sessions(result: &Value) -> Vec<SessionEntry> {
    result["sessions"]
        .as_array()
        .map(|sessions| {
            sessions
                .iter()
                .filter_map(|session| {
                    Some(SessionEntry {
                        session_id: session["sessionId"].as_str()?.to_string(),
                        agent_id: session["agentId"].as_str().unwrap_or_default().to_string(),
                        cwd: session["cwd"].as_str().map(str::to_string),
                        title: session["title"].as_str().map(str::to_string),
                        turn_running: session["turnRunning"].as_bool().unwrap_or(false),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Parses `serverInfo` from an `initialize` result into a display string.
#[must_use]
pub fn parse_server_info(result: &Value) -> Option<String> {
    let name = result["serverInfo"]["name"].as_str()?;
    let version = result["serverInfo"]["version"].as_str().unwrap_or_default();
    if version.is_empty() { Some(name.to_string()) } else { Some(format!("{name} v{version}")) }
}

/// Parses ACP `modes` state (`{ currentModeId, availableModes }`).
#[must_use]
pub fn parse_modes(modes: &Value) -> (Option<String>, Vec<SelectOption>) {
    let current = modes["currentModeId"].as_str().map(str::to_string);
    let available = modes["availableModes"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let id = item["id"].as_str()?.to_string();
                    let label = item["name"].as_str().unwrap_or(&id).to_string();
                    Some(SelectOption { id, label })
                })
                .collect()
        })
        .unwrap_or_default();
    (current, available)
}

/// Parses a select config option matching `target` (by `category` or `id`).
///
/// Handles both flat option lists (`[{ value, name }]`) and grouped option
/// lists (`[{ group, name, options: [{ value, name }] }]`).
#[must_use]
pub fn parse_config_select(
    config_options: &Value,
    target: &str,
) -> (Option<String>, Vec<SelectOption>) {
    let Some(list) = config_options.as_array() else {
        return (None, Vec::new());
    };
    let Some(entry) = list
        .iter()
        .find(|opt| opt["category"].as_str() == Some(target) || opt["id"].as_str() == Some(target))
    else {
        return (None, Vec::new());
    };
    let current = entry["currentValue"].as_str().map(str::to_string);
    let mut parsed = Vec::new();
    if let Some(options) = entry["options"].as_array() {
        for item in options {
            if let Some(group_items) = item["options"].as_array() {
                for nested in group_items {
                    push_select_option(&mut parsed, nested);
                }
            } else {
                push_select_option(&mut parsed, item);
            }
        }
    }
    (current, parsed)
}

fn push_select_option(out: &mut Vec<SelectOption>, item: &Value) {
    let Some(id) = item["value"].as_str().or_else(|| item["id"].as_str()) else {
        return;
    };
    let label = item["name"].as_str().unwrap_or(id).to_string();
    out.push(SelectOption { id: id.to_string(), label });
}

/// Parses ACP `plan` entries into structured items with status.
#[must_use]
pub fn parse_plan(entries: &Value) -> Vec<PlanItem> {
    entries
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|entry| {
                    let content = entry["content"].as_str()?.to_string();
                    let status = entry["status"].as_str().unwrap_or("pending").to_string();
                    Some(PlanItem { content, status })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Text content of one ACP content block, when it is text.
#[must_use]
pub fn content_text(content: &Value) -> Option<&str> {
    content["text"].as_str()
}

/// Rendered label for one approval option.
#[must_use]
pub fn option_label(option: &Value) -> String {
    option["name"].as_str().or_else(|| option["optionId"].as_str()).unwrap_or("option").to_string()
}

/// Maps an approval option kind to the wire decision value.
#[must_use]
pub fn decision_for_option(option: &Value) -> &'static str {
    match option["kind"].as_str().unwrap_or_default() {
        "allow_always" => "allow_always",
        "allow_once" => "allow",
        _ => "deny",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_ids_and_methods_are_preserved() {
        let frame = request(7, SESSION_NEW, json!({}));
        assert_eq!(frame["id"], 7);
        assert_eq!(frame["method"], SESSION_NEW);
    }

    #[test]
    fn session_rows_parse_missing_fields_defensively() {
        let sessions = parse_sessions(&json!({
            "sessions": [
                { "sessionId": "s-1", "agentId": "a", "cwd": "/work/ee" },
                { "agentId": "missing-id" }
            ]
        }));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, "s-1");
        assert_eq!(sessions[0].cwd.as_deref(), Some("/work/ee"));
        assert!(!sessions[0].turn_running);
    }

    #[test]
    fn option_kinds_map_to_decisions() {
        assert_eq!(decision_for_option(&json!({ "kind": "allow_once" })), "allow");
        assert_eq!(decision_for_option(&json!({ "kind": "allow_always" })), "allow_always");
        assert_eq!(decision_for_option(&json!({ "kind": "reject_once" })), "deny");
    }

    #[test]
    fn modes_and_grouped_model_config_options_parse() {
        let (mode, modes) = parse_modes(&json!({
            "currentModeId": "ask",
            "availableModes": [
                { "id": "ask", "name": "Ask" },
                { "id": "code", "name": "Code" }
            ]
        }));
        assert_eq!(mode.as_deref(), Some("ask"));
        assert_eq!(modes.len(), 2);
        assert_eq!(modes[1].label, "Code");

        let (model, models) = parse_config_select(
            &json!([
                {
                    "id": "model",
                    "category": "model",
                    "currentValue": "gpt-5",
                    "options": [
                        {
                            "group": "openai",
                            "options": [
                                { "value": "gpt-5", "name": "GPT-5" }
                            ]
                        }
                    ]
                }
            ]),
            "model",
        );
        assert_eq!(model.as_deref(), Some("gpt-5"));
        assert_eq!(models, vec![SelectOption { id: "gpt-5".into(), label: "GPT-5".into() }]);
    }

    #[test]
    fn plan_entries_preserve_status_with_pending_default() {
        let plan = parse_plan(&json!([
            { "content": "Read file", "status": "completed" },
            { "content": "Edit code" }
        ]));
        assert_eq!(
            plan,
            vec![
                PlanItem { content: "Read file".into(), status: "completed".into() },
                PlanItem { content: "Edit code".into(), status: "pending".into() },
            ]
        );
    }
}
