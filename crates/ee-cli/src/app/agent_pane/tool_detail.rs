//! Tool-call detail formatting for the agents transcript.
//!
//! Detail is line-oriented: metadata lines followed by `input:` and `output:`
//! sections containing pretty-printed JSON. Raw JSON is structurally redacted
//! before formatting, and the caller applies configured secret-value redaction.

use ee_agent_host::ToolCallState;
use ee_agent_protocol::{ToolCallContent, ToolCallLocation, ToolKind};
use serde_json::Value;

use super::format::content_block_text;

pub(super) fn tool_kind_label(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "read",
        ToolKind::Edit => "edit",
        ToolKind::Delete => "delete",
        ToolKind::Move => "move",
        ToolKind::Search => "search",
        ToolKind::Execute => "execute",
        ToolKind::Think => "think",
        ToolKind::Fetch => "fetch",
        ToolKind::SwitchMode => "switch_mode",
        ToolKind::Other => "other",
        // Non-exhaustive upstream.
        _ => "other",
    }
}

pub(super) fn tool_call_content_summary(content: &ToolCallContent) -> String {
    match content {
        ToolCallContent::Content(content) => content_block_text(&content.content),
        ToolCallContent::Diff(diff) => {
            let path = diff.path.display();
            if diff.old_text.is_some() {
                format!("diff: {path}")
            } else {
                format!("diff: new file {path}")
            }
        }
        ToolCallContent::Terminal(terminal) => {
            format!("terminal: {}", terminal.terminal_id.0)
        }
        // Non-exhaustive upstream.
        _ => String::from("content: [unknown]"),
    }
}

fn tool_call_location_summary(location: &ToolCallLocation) -> String {
    match location.line {
        Some(line) => format!("{}:{line}", location.path.display()),
        None => location.path.display().to_string(),
    }
}

pub(super) fn tool_call_detail_from_state(tool_call: &ToolCallState) -> String {
    if tool_call.kind == ToolKind::Fetch {
        // ACP may carry remote request/response bytes in generic content or raw
        // fields. Keep lifecycle visible without treating that content as local
        // transcript, planner, or export data.
        return String::from(
            "kind: fetch · external content: untrusted · remote payload withheld · use source provenance from tool result",
        );
    }
    let mut sections = vec![format!("kind: {}", tool_kind_label(tool_call.kind))];
    if let Some(name) = &tool_call.name
        && !name.trim().is_empty()
    {
        sections.push(format!("name: {name}"));
    }

    if !tool_call.content.is_empty() {
        let content = tool_call
            .content
            .iter()
            .map(tool_call_content_summary)
            .filter(|item| !item.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" | ");
        if !content.is_empty() {
            sections.push(format!("content: {content}"));
        }
    }

    if !tool_call.locations.is_empty() {
        let locations = tool_call
            .locations
            .iter()
            .map(tool_call_location_summary)
            .collect::<Vec<_>>()
            .join(", ");
        sections.push(format!("locations: {locations}"));
    }

    if let Some(input) = &tool_call.raw_input {
        sections.push(format!("input:\n{}", pretty_json(input)));
    }
    if let Some(output) = &tool_call.raw_output {
        sections.push(format!("output:\n{}", pretty_json(output)));
    }

    sections.join("\n")
}

/// Cap per input/output section so a large tool payload cannot flood the
/// transcript or the session journal.
const MAX_JSON_DETAIL_BYTES: usize = 16 * 1024;

/// Pretty-prints raw JSON after structural redaction. Some agents send tool
/// arguments as a JSON-encoded string; parse and reformat those too.
fn pretty_json(value: &Value) -> String {
    let text = if let Some(text) = value.as_str() {
        if let Ok(parsed) = serde_json::from_str::<Value>(text) {
            let redacted = ee_agent_host::redact::redact_json(&parsed);
            serde_json::to_string_pretty(&redacted).unwrap_or_else(|_| text.to_string())
        } else {
            text.to_string()
        }
    } else {
        let redacted = ee_agent_host::redact::redact_json(value);
        serde_json::to_string_pretty(&redacted).unwrap_or_else(|_| value.to_string())
    };
    truncate_json(text)
}

fn truncate_json(mut text: String) -> String {
    if text.len() <= MAX_JSON_DETAIL_BYTES {
        return text;
    }
    let mut end = MAX_JSON_DETAIL_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str("\n… [truncated]");
    text
}

#[cfg(test)]
mod tests {
    use ee_agent_host::ToolCallState;
    use ee_agent_protocol::{ToolCallStatus, ToolKind};
    use serde_json::json;

    use super::tool_call_detail_from_state;

    fn state() -> ToolCallState {
        ToolCallState {
            tool_call_id: String::from("call_1"),
            name: Some(String::from("ee_terminal_create")),
            title: String::from("Run tests"),
            kind: ToolKind::Execute,
            status: ToolCallStatus::Completed,
            content: Vec::new(),
            locations: Vec::new(),
            raw_input: None,
            raw_output: None,
        }
    }

    #[test]
    fn input_and_output_are_labelled_and_pretty_printed() {
        let mut state = state();
        state.raw_input = Some(json!({ "command": "cargo test", "token": "secret-value" }));
        state.raw_output = Some(json!({ "exit_code": 0 }));

        let detail = tool_call_detail_from_state(&state);
        assert!(detail.contains("name: ee_terminal_create"), "{detail}");
        assert!(
            detail.contains("input:\n{\n  \"command\": \"cargo test\",\n  \"token\": \"***\"\n}"),
            "{detail}"
        );
        assert!(detail.contains("output:\n{\n  \"exit_code\": 0\n}"), "{detail}");
        assert!(!detail.contains("secret-value"), "{detail}");
    }

    #[test]
    fn json_encoded_string_arguments_are_reformatted() {
        let mut state = state();
        state.raw_input = Some(json!(r#"{"path":"src/lib.rs"}"#));
        let detail = tool_call_detail_from_state(&state);
        assert!(detail.contains("input:\n{\n  \"path\": \"src/lib.rs\"\n}"), "{detail}");
    }

    #[test]
    fn huge_payloads_are_truncated() {
        let mut state = state();
        state.raw_output = Some(json!({ "blob": "x".repeat(40_000) }));
        let detail = tool_call_detail_from_state(&state);
        assert!(detail.contains("[truncated]"), "{detail}");
        assert!(detail.len() < 20_000, "bounded detail, len={}", detail.len());
    }
}
