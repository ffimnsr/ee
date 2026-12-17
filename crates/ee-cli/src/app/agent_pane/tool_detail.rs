//! Tool-call detail formatting for the agents transcript.
//!
//! Detail is line-oriented: metadata lines followed by `input:` and `output:`
//! sections containing pretty-printed JSON. Raw JSON is structurally redacted
//! before formatting, and the caller applies configured secret-value redaction.

use ee_agent_host::ToolCallState;
use ee_agent_protocol::{ToolCallContent, ToolCallLocation, ToolKind};
use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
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
        let mut content = String::new();
        for summary in tool_call
            .content
            .iter()
            .map(tool_call_content_summary)
            .filter(|item| !item.trim().is_empty())
        {
            let summary = truncate_detail_text(summary, MAX_JSON_DETAIL_BYTES);
            if content.is_empty() {
                let already_truncated = summary.ends_with(TRUNCATED_SUFFIX);
                content.push_str(&summary);
                if already_truncated {
                    break;
                }
                continue;
            }
            if content.len().saturating_add(3).saturating_add(summary.len()) > MAX_JSON_DETAIL_BYTES
            {
                content.push_str(TRUNCATED_SUFFIX);
                break;
            }
            content.push_str(" | ");
            content.push_str(&summary);
        }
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

    truncate_detail_text(sections.join("\n"), MAX_TOOL_DETAIL_BYTES)
}

/// Cap each detail section so a large tool payload cannot flood the transcript
/// or the session journal.
const MAX_JSON_DETAIL_BYTES: usize = 16 * 1024;

/// Upper bound on the complete rendered tool detail after joining all sections.
const MAX_TOOL_DETAIL_BYTES: usize = 64 * 1024;

const TRUNCATED_SUFFIX: &str = "\n… [truncated]";

/// Pretty-prints raw JSON after structural redaction. Some agents send tool
/// arguments as a JSON-encoded string; parse and reformat those too. Output is
/// capped while streaming so a huge payload is never cloned, re-serialized in
/// full, or retained beyond the display bound.
fn pretty_json(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        if let Ok(parsed) = serde_json::from_str::<Value>(text) {
            return bounded_redacted_pretty(&parsed);
        }
        return truncate_detail_text(text.to_string(), MAX_JSON_DETAIL_BYTES);
    }
    bounded_redacted_pretty(value)
}

/// Serializes one JSON value to bounded pretty text, redacting secret-like
/// object entries on the fly instead of cloning the whole tree first.
fn bounded_redacted_pretty(value: &Value) -> String {
    let mut writer = BoundedJsonWriter::new(MAX_JSON_DETAIL_BYTES);
    let serialized = {
        let mut serializer = serde_json::Serializer::pretty(&mut writer);
        RedactedValue(value).serialize(&mut serializer)
    };
    let mut text = match std::str::from_utf8(&writer.bytes) {
        Ok(text) => text.to_string(),
        Err(error) => String::from_utf8_lossy(&writer.bytes[..error.valid_up_to()]).into_owned(),
    };
    if writer.truncated {
        text.push_str(TRUNCATED_SUFFIX);
        return text;
    }
    if serialized.is_err() {
        return truncate_detail_text(value.to_string(), MAX_JSON_DETAIL_BYTES);
    }
    text
}

struct RedactedValue<'a>(&'a Value);

impl Serialize for RedactedValue<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self.0 {
            Value::Array(values) => {
                let mut seq = serializer.serialize_seq(Some(values.len()))?;
                for value in values {
                    seq.serialize_element(&RedactedValue(value))?;
                }
                seq.end()
            }
            Value::Object(values) => {
                let mut map = serializer.serialize_map(Some(values.len()))?;
                for (key, value) in values {
                    if ee_agent_host::redact::is_secret_key(key) {
                        map.serialize_entry(key, "***")?;
                    } else {
                        map.serialize_entry(key, &RedactedValue(value))?;
                    }
                }
                map.end()
            }
            other => other.serialize(serializer),
        }
    }
}

struct BoundedJsonWriter {
    bytes: Vec<u8>,
    limit: usize,
    truncated: bool,
}

impl BoundedJsonWriter {
    fn new(limit: usize) -> Self {
        Self { bytes: Vec::with_capacity(limit.min(64 * 1024)), limit, truncated: false }
    }
}

impl std::io::Write for BoundedJsonWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let remaining = self.limit.saturating_sub(self.bytes.len());
        if remaining == 0 {
            self.truncated = true;
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "tool detail display limit reached",
            ));
        }
        let take = remaining.min(data.len());
        self.bytes.extend_from_slice(&data[..take]);
        if take < data.len() {
            self.truncated = true;
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "tool detail display limit reached",
            ));
        }
        Ok(take)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn truncate_detail_text(mut text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str(TRUNCATED_SUFFIX);
    text
}

#[cfg(test)]
mod tests {
    use ee_agent_host::ToolCallState;
    use ee_agent_protocol::{
        Content, ContentBlock, TextContent, ToolCallContent, ToolCallStatus, ToolKind,
    };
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

    #[test]
    fn huge_content_sections_are_truncated() {
        let mut state = state();
        state.content = vec![ToolCallContent::Content(Content::new(ContentBlock::Text(
            TextContent::new("x".repeat(100_000)),
        )))];
        let detail = tool_call_detail_from_state(&state);
        assert!(detail.contains("content: "), "{detail}");
        assert!(detail.contains("[truncated]"), "{detail}");
        assert!(detail.len() < 20_000, "bounded content detail, len={}", detail.len());
    }
}
