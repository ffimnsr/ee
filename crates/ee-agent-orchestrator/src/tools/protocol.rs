//! Protocol-aware tool-surface filtering.
//!
//! ACP v2 removed the client filesystem and terminal methods (`fs/*`,
//! `terminal/*`). Native bridge builtins for those operations still exist for
//! v1 connections, but on v2 they must never be advertised or planned: the
//! client-side surface is exposed through MCP tools (`ee_read_text_file`,
//! `ee_write_text_file`, `ee_terminal_*`) instead. `cargo_check` also routes
//! through the removed terminal methods when unadapted, so it is hidden from
//! the model on v2 as well.

use std::collections::HashSet;

use super::ToolDefinition;

/// Native bridge tools backed by ACP v1 client methods removed in v2.
const V2_REMOVED_NATIVE_TOOLS: &[&str] = &[
    "read_file",
    "write_file",
    "create_terminal",
    "terminal_output",
    "wait_for_terminal_exit",
    "kill_terminal",
    "release_terminal",
    "cargo_check",
];

/// Returns the effective model-facing tool definitions for one connection.
///
/// The existing canonical duplicate suppression runs first, then v2 removes
/// every native bridge tool whose underlying client method is gone. An
/// explicit visibility set narrows the result but cannot re-expose a removed
/// client method on v2 because calling it would fail closed on the wire.
pub(crate) fn canonical_tool_definitions_for_protocol(
    definitions: Vec<ToolDefinition>,
    visible: Option<&HashSet<String>>,
    is_v2: bool,
) -> Vec<ToolDefinition> {
    let definitions = super::canonical_tool_definitions(definitions, visible);
    if !is_v2 {
        return definitions;
    }
    definitions
        .into_iter()
        .filter(|tool| !V2_REMOVED_NATIVE_TOOLS.contains(&tool.name.as_str()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(name: &str) -> ToolDefinition {
        ToolDefinition::new(name, "test")
    }

    fn names(definitions: Vec<ToolDefinition>) -> Vec<String> {
        definitions.into_iter().map(|definition| definition.name).collect()
    }

    #[test]
    fn v2_hides_every_removed_native_bridge_tool() {
        let tools = [
            "read_file",
            "write_file",
            "create_terminal",
            "terminal_output",
            "wait_for_terminal_exit",
            "kill_terminal",
            "release_terminal",
            "cargo_check",
            "ask_user",
            "ee_read_text_file",
            "ee_write_text_file",
            "ee_terminal_create",
            "ee_terminal_wait_long",
            "ee_terminal_output",
            "ee_terminal_kill",
            "ee_terminal_release",
            "ee_terminal_open",
            "ee_terminal_list",
            "ee_terminal_input",
            "ee_terminal_resize",
            "ee_terminal_screen",
            "ee_terminal_wait_activity",
        ];
        let kept = names(canonical_tool_definitions_for_protocol(
            tools.iter().map(|name| definition(name)).collect(),
            None,
            true,
        ));
        assert_eq!(
            kept,
            vec![
                "ask_user",
                "ee_read_text_file",
                "ee_write_text_file",
                "ee_terminal_create",
                "ee_terminal_wait_long",
                "ee_terminal_output",
                "ee_terminal_kill",
                "ee_terminal_release",
                "ee_terminal_open",
                "ee_terminal_list",
                "ee_terminal_input",
                "ee_terminal_resize",
                "ee_terminal_screen",
                "ee_terminal_wait_activity",
            ]
        );
    }

    #[test]
    fn v1_keeps_native_tools_without_mcp_duplicates() {
        let tools = vec![definition("read_file"), definition("create_terminal")];
        assert_eq!(
            names(canonical_tool_definitions_for_protocol(tools.clone(), None, false)),
            vec!["read_file", "create_terminal"]
        );
        assert_eq!(
            names(canonical_tool_definitions_for_protocol(tools, None, true)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn v2_explicit_visibility_cannot_restore_removed_methods() {
        let visible = HashSet::from([String::from("read_file"), String::from("ee_read_text_file")]);
        let tools = vec![definition("read_file"), definition("ee_read_text_file")];
        assert_eq!(
            names(canonical_tool_definitions_for_protocol(tools, Some(&visible), true)),
            vec!["ee_read_text_file"]
        );
    }

    #[test]
    fn v1_suppresses_duplicate_terminal_bridge_tools_when_ee_proxy_advertises_them() {
        let tools = [
            "create_terminal",
            "terminal_output",
            "wait_for_terminal_exit",
            "kill_terminal",
            "release_terminal",
            "ee_terminal_create",
            "ee_terminal_output",
            "ee_terminal_wait",
            "ee_terminal_kill",
            "ee_terminal_release",
            "ask_user",
        ];
        let kept = names(canonical_tool_definitions_for_protocol(
            tools.iter().map(|name| definition(name)).collect(),
            None,
            false,
        ));
        assert_eq!(
            kept,
            vec![
                "ee_terminal_create",
                "ee_terminal_output",
                "ee_terminal_wait",
                "ee_terminal_kill",
                "ee_terminal_release",
                "ask_user",
            ]
        );
    }
}
