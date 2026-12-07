//! Provider-facing MCP tool name resolution.
//!
//! Some upstream model providers reject dots and other punctuation in
//! function/tool names, so every model-facing MCP tool name must be
//! provider-compatible (`[A-Za-z0-9_]` only).  The ee proxy already exposes
//! `ee_*` names, so those pass through after sanitization; every other
//! server's tools are namespaced as `mcp_<server>_<tool>`.  A reversible
//! display → (server, original) mapping is kept for dispatch, and sanitized
//! name collisions fail closed before any tool is advertised to the model.

use std::collections::HashMap;

/// The wire name of the ee MCP proxy (ACP and stdio fallback).
pub(crate) const EE_SERVER_NAME: &str = ee_mcp::EE_PROXY_SERVER_NAME;

/// One resolved model-facing tool name with its reversible dispatch target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedToolName {
    /// Provider-compatible name advertised to the model.
    pub display_name: String,
    /// The server's wire name (dispatch target).
    pub server_id: String,
    /// The original MCP tool name (dispatch target).
    pub original_name: String,
}

/// Whether `name` contains characters some providers reject in tool names.
#[must_use]
pub(crate) fn has_disallowed_character(name: &str) -> bool {
    ee_mcp::has_disallowed_tool_name_character(name)
}

/// Resolves the provider-facing name for one MCP tool through the shared
/// ee-mcp definition, so the TUI and orchestrator never diverge.
#[must_use]
pub(crate) fn resolve_tool_name(server_name: &str, tool_name: &str) -> Option<ResolvedToolName> {
    let display_name = ee_mcp::provider_tool_name(server_name, tool_name)?;
    Some(ResolvedToolName {
        display_name,
        server_id: server_name.to_string(),
        original_name: tool_name.to_string(),
    })
}

/// Fail-closed display-name allocation across all MCP servers of a session.
///
/// The first tool claiming a display name keeps it; later duplicates are
/// rejected with a diagnostic naming both original tools and never advertised
/// to the model.
#[derive(Debug, Default)]
pub(crate) struct DisplayNameAllocator {
    taken: HashMap<String, (String, String)>,
}

impl DisplayNameAllocator {
    /// Creates an empty allocator.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Reserves `display_name`; fails closed on a duplicate and names both
    /// colliding server/tool pairs.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic when the name was already claimed.
    pub(crate) fn try_reserve(
        &mut self,
        display_name: &str,
        server_id: &str,
        original_name: &str,
    ) -> Result<(), String> {
        match self.taken.entry(display_name.to_string()) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert((server_id.to_string(), original_name.to_string()));
                Ok(())
            }
            std::collections::hash_map::Entry::Occupied(slot) => {
                let (existing_server, existing_tool) = slot.get();
                Err(format!(
                    "MCP tool name collision after sanitization: {existing_server}/{existing_tool} and {server_id}/{original_name} both map to {display_name}; rename one tool or server"
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ee_proxy_tools_pass_through_with_ee_prefix() {
        let resolved = resolve_tool_name("ee", "ee_workspace_roots").expect("resolves");
        assert_eq!(resolved.display_name, "ee_workspace_roots");
        assert_eq!(resolved.server_id, "ee");
        assert_eq!(resolved.original_name, "ee_workspace_roots");
    }

    #[test]
    fn ee_proxy_tools_sanitize_dots_like_the_legacy_rename() {
        let resolved = resolve_tool_name("ee", "ee.workspace_roots").expect("resolves");
        assert_eq!(resolved.display_name, "ee_workspace_roots");
        assert_eq!(resolved.original_name, "ee.workspace_roots", "dispatch keeps the original");
    }

    #[test]
    fn external_tools_are_namespaced_under_mcp_prefix() {
        let resolved = resolve_tool_name("filesystem", "read.file").expect("resolves");
        assert_eq!(resolved.display_name, "mcp_filesystem_read_file");
        assert_eq!(resolved.server_id, "filesystem");
        assert_eq!(resolved.original_name, "read.file");
    }

    #[test]
    fn external_server_ids_with_dots_are_sanitized() {
        let resolved = resolve_tool_name("my.server", "list").expect("resolves");
        assert_eq!(resolved.display_name, "mcp_my_server_list");
        assert_eq!(resolved.server_id, "my.server", "dispatch keeps the wire server id");
    }

    #[test]
    fn empty_components_fail_closed() {
        assert!(resolve_tool_name("", "tool").is_none());
        assert!(resolve_tool_name("server", "").is_none());
    }

    #[test]
    fn punctuation_only_names_sanitize_to_underscores() {
        // Every disallowed character becomes `_`, so a punctuation-only name
        // is still a valid provider-compatible name (never empty).
        let resolved = resolve_tool_name("...", "tool").expect("sanitizes");
        assert_eq!(resolved.display_name, "mcp_____tool");
        let resolved = resolve_tool_name("server", "!!!").expect("sanitizes");
        assert_eq!(resolved.display_name, "mcp_server____");
    }

    #[test]
    fn every_resolved_name_is_provider_compatible() {
        for server in ["ee", "filesystem", "my.server", "data-tools"] {
            for tool in ["plain", "read.file", "do-thing", "x/y", "a b"] {
                if let Some(resolved) = resolve_tool_name(server, tool) {
                    assert!(
                        !has_disallowed_character(&resolved.display_name),
                        "{} must be provider-compatible",
                        resolved.display_name
                    );
                    assert!(!resolved.display_name.contains('.'));
                }
            }
        }
    }

    #[test]
    fn allocator_rejects_duplicates_fail_closed() {
        let mut allocator = DisplayNameAllocator::new();
        assert!(allocator.try_reserve("mcp_a_tool", "a", "tool").is_ok());
        let error =
            allocator.try_reserve("mcp_a_tool", "b", "tool").expect_err("duplicate rejected");
        assert!(error.contains("collision"), "{error}");
        assert!(error.contains("a/tool"), "{error}");
        assert!(error.contains("b/tool"), "{error}");
    }
}
