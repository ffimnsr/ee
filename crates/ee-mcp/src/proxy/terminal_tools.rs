//! Terminal MCP tool definitions extracted from `all_tools.rs`.

use super::*;
use serde_json::json;

/// Fixed terminal tool schemas in their original advertisement order.
pub(super) fn terminal_tool_definitions() -> Vec<Tool> {
    vec![
        Tool::new(
            "ee_terminal_create",
            "Start a terminal in the editor workspace running a command.",
            schema(json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "args": { "type": "array", "items": { "type": "string" } },
                    "cwd": { "type": "string" },
                    "env": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                    },
                },
                "required": ["command"],
            })),
        ),
        Tool::new(
            "ee_terminal_output",
            "Return bounded retained output, running state, elapsedMs, and exit status for one terminal owned by this agent session. Inspect this before killing a command that may be running too long.",
            schema(json!({
                "type": "object",
                "properties": { "terminal_id": { "type": "string" } },
                "required": ["terminal_id"],
                "additionalProperties": false,
            })),
        ),
        Tool::new(
            "ee_terminal_output_since",
            "Return bounded stdout/stderr chunks after since_seq for one terminal owned by this agent session.",
            schema(json!({
                "type": "object",
                "properties": {
                    "terminal_id": { "type": "string" },
                    "since_seq": { "type": "integer", "minimum": 0 }
                },
                "required": ["terminal_id", "since_seq"],
                "additionalProperties": false,
            })),
        ),
        Tool::new(
            "ee_terminal_wait",
            "Wait using the host default timeout for one terminal owned by this agent session.",
            schema(json!({
                "type": "object",
                "properties": { "terminal_id": { "type": "string" } },
                "required": ["terminal_id"],
                "additionalProperties": false,
            })),
        ),
        Tool::new(
            "ee_terminal_wait_long",
            "Wait up to bounded timeout_ms for one terminal owned by this agent session.",
            schema(json!({
                "type": "object",
                "properties": {
                    "terminal_id": { "type": "string" },
                    "timeout_ms": { "type": "integer", "minimum": 1 }
                },
                "required": ["terminal_id", "timeout_ms"],
                "additionalProperties": false,
            })),
        ),
        Tool::new(
            "ee_terminal_kill",
            "Terminate one terminal owned by this agent session.",
            schema(json!({
                "type": "object",
                "properties": { "terminal_id": { "type": "string" } },
                "required": ["terminal_id"],
                "additionalProperties": false,
            })),
        ),
        Tool::new(
            "ee_terminal_release",
            "Release host resources and retained output for one terminal owned by this agent session.",
            schema(json!({
                "type": "object",
                "properties": { "terminal_id": { "type": "string" } },
                "required": ["terminal_id"],
                "additionalProperties": false,
            })),
        ),
        Tool::new(
            "ee_terminal_open",
            "Open one interactive PTY session owned by this agent session using a direct argv executable. Optional command defaults to $SHELL (fallback /bin/sh); geometry is clamped to the PTY bounds. Returns terminal_id. Interactive output is not validation evidence.",
            schema(json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "minLength": 1 },
                    "args": { "type": "array", "items": { "type": "string" } },
                    "cwd": { "type": "string" },
                    "env": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                    },
                    "cols": { "type": "integer", "minimum": 20, "maximum": 400 },
                    "rows": { "type": "integer", "minimum": 5, "maximum": 200 },
                    "name": { "type": "string", "minLength": 1, "maxLength": 128 },
                },
                "additionalProperties": false,
            })),
        ),
        Tool::new(
            "ee_terminal_list",
            "List bounded command and PTY terminals owned by this agent session with kind, name, command, cwd, running state, exit status, timings, output totals, and PTY geometry/revisions.",
            schema(json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            })),
        ),
        Tool::new(
            "ee_terminal_input",
            "Write bounded raw UTF-8 input bytes (max 64 KiB per call, newline included by caller) to an owned running PTY terminal. Requires an owning approved interactive session and is denied in read-only modes.",
            schema(json!({
                "type": "object",
                "properties": {
                    "terminal_id": { "type": "string", "minLength": 1, "maxLength": 160 },
                    "input": { "type": "string", "maxLength": 65536 },
                },
                "required": ["terminal_id", "input"],
                "additionalProperties": false,
            })),
        ),
        Tool::new(
            "ee_terminal_resize",
            "Resize an owned PTY terminal to cols/rows within 20..=400 by 5..=200, updating geometry and screen revision. Denied in read-only modes.",
            schema(json!({
                "type": "object",
                "properties": {
                    "terminal_id": { "type": "string", "minLength": 1, "maxLength": 160 },
                    "cols": { "type": "integer", "minimum": 20, "maximum": 400 },
                    "rows": { "type": "integer", "minimum": 5, "maximum": 200 },
                },
                "required": ["terminal_id", "cols", "rows"],
                "additionalProperties": false,
            })),
        ),
        Tool::new(
            "ee_terminal_screen",
            "Return one bounded rendered screen snapshot for an owned PTY terminal: visible text, cursor, dimensions, alternate-screen flag, revisions, running state, and exit status. Raw history stays in output/output_since.",
            schema(json!({
                "type": "object",
                "properties": {
                    "terminal_id": { "type": "string", "minLength": 1, "maxLength": 160 },
                },
                "required": ["terminal_id"],
                "additionalProperties": false,
            })),
        ),
        Tool::new(
            "ee_terminal_wait_activity",
            "Wait a bounded timeout (max 300000 ms) for raw output sequence advance, screen revision advance, process exit, or timeout on an owned terminal. Avoids busy polling and returns bounded new output chunks with the observed revisions.",
            schema(json!({
                "type": "object",
                "properties": {
                    "terminal_id": { "type": "string", "minLength": 1, "maxLength": 160 },
                    "timeout_ms": { "type": "integer", "minimum": 1, "maximum": 300000 },
                    "after_seq": { "type": "integer", "minimum": 0 },
                    "after_revision": { "type": "integer", "minimum": 0 },
                },
                "required": ["terminal_id"],
                "additionalProperties": false,
            })),
        ),
    ]
}
