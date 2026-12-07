//! Provider-facing MCP tool names.
//!
//! Model providers reject punctuation in function names, so every MCP tool
//! advertised to an orchestrator model must be provider-compatible
//! (`[A-Za-z0-9_]`). This is the one place that transformation is defined;
//! the orchestrator and the TUI browse surface share it.

/// The wire name of the ee MCP proxy (ACP and stdio fallback).
pub const EE_PROXY_SERVER_NAME: &str = "ee";

/// Namespace prefix for tools of external (non-ee) MCP servers.
pub const EXTERNAL_MCP_TOOL_PREFIX: &str = "mcp_";

/// Whether `name` contains characters some providers reject in tool names.
#[must_use]
pub fn has_disallowed_tool_name_character(name: &str) -> bool {
    name.chars().any(|ch| !(ch.is_ascii_alphanumeric() || ch == '_'))
}

fn sanitize_component(component: &str) -> String {
    component
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || ch == '_' { ch } else { '_' })
        .collect()
}

/// Resolves the provider-facing name for one MCP tool.
///
/// ee proxy tools keep their `ee_<tool>` names; external tools become
/// `mcp_<server>_<tool>`. Both components are sanitized. Returns `None` when
/// any component is empty after sanitization.
#[must_use]
pub fn provider_tool_name(server_name: &str, tool_name: &str) -> Option<String> {
    if tool_name.is_empty() {
        return None;
    }
    if server_name == EE_PROXY_SERVER_NAME {
        let display = sanitize_component(tool_name);
        return (!display.is_empty()).then_some(display);
    }
    let server = sanitize_component(server_name);
    let tool = sanitize_component(tool_name);
    if server.is_empty() || tool.is_empty() {
        return None;
    }
    Some(format!("{EXTERNAL_MCP_TOOL_PREFIX}{server}_{tool}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ee_proxy_tools_keep_their_prefix_and_dispatch_name() {
        assert_eq!(
            provider_tool_name("ee", "ee_workspace_roots").as_deref(),
            Some("ee_workspace_roots")
        );
        assert_eq!(
            provider_tool_name("ee", "ee.workspace_roots").as_deref(),
            Some("ee_workspace_roots")
        );
    }

    #[test]
    fn external_tools_are_namespaced_and_sanitized() {
        assert_eq!(
            provider_tool_name("filesystem", "read.file").as_deref(),
            Some("mcp_filesystem_read_file")
        );
        assert_eq!(provider_tool_name("my.server", "list").as_deref(), Some("mcp_my_server_list"));
    }

    #[test]
    fn empty_components_fail_closed() {
        assert!(provider_tool_name("", "tool").is_none());
        assert!(provider_tool_name("server", "").is_none());
    }

    #[test]
    fn every_name_is_provider_compatible() {
        for server in ["ee", "filesystem", "my.server", "data-tools"] {
            for tool in ["plain", "read.file", "do-thing", "x/y", "a b"] {
                let name = provider_tool_name(server, tool).expect("resolves");
                assert!(!has_disallowed_tool_name_character(&name), "{name}");
            }
        }
    }
}
