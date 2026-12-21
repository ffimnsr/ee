//! Side-effect classification of MCP tools.
//!
//! Classification runs on the *original* MCP tool name plus configured
//! metadata — never on sanitized display names — so write/execute tools
//! cannot be laundered into read class by a name sanitizer.  The ee proxy
//! The ee proxy tools reuse their pinned manifest classification. External
//! tools default to the conservative spec: write class with the overwrite
//! destructive subclass, which the default policy denies and any
//! write-allowing policy still gates behind an explicit subclass allowance.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use ee_mcp::SideEffectClass as EeProxySideEffectClass;

use crate::destructive_policy::SideEffectSubclass;
use crate::tools::SideEffectClass;

use super::names::EE_SERVER_NAME;

/// Default per-request timeout for MCP connect/discover/list/call rounds.
pub(crate) const DEFAULT_MCP_REQUEST_TIMEOUT_MS: u64 = 30_000;

/// One explicit side-effect classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolClassSpec {
    /// Side-effect class driving the policy engine.
    pub class: SideEffectClass,
    /// Destructive subclass, when the tool deletes, overwrites, kills, or
    /// touches the network; denied by default policy.
    pub subclass: Option<SideEffectSubclass>,
}

/// MCP tool bridging policy (provider-level knobs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolPolicy {
    /// Per-request timeout in milliseconds for MCP connect, discover,
    /// tools/list, and tools/call rounds.
    pub request_timeout_ms: u64,
    /// Exact original-tool-name → classification overrides, consulted before
    /// the built-in ee proxy table and the conservative default.  Keys match
    /// the *original* MCP tool name (e.g. `write.file`), never the sanitized
    /// display name.
    pub classification_overrides: BTreeMap<String, McpToolClassSpec>,
}

impl Default for McpToolPolicy {
    fn default() -> Self {
        Self {
            request_timeout_ms: DEFAULT_MCP_REQUEST_TIMEOUT_MS,
            classification_overrides: BTreeMap::new(),
        }
    }
}

/// The conservative default for unclassified MCP tools.
///
/// Write class plus the overwrite destructive subclass: the default policy
/// denies the call outright, and even a write-allowing policy requires an
/// explicit subclass allowance — an approval gate — before the tool runs.
#[must_use]
pub(crate) fn conservative_default() -> McpToolClassSpec {
    McpToolClassSpec {
        class: SideEffectClass::Write,
        subclass: Some(SideEffectSubclass::Overwrite),
    }
}

/// Classifies one MCP tool from its original name and configured metadata.
#[must_use]
pub(crate) fn classify_tool(
    server_name: &str,
    tool_name: &str,
    policy: &McpToolPolicy,
) -> McpToolClassSpec {
    if let Some(spec) = policy.classification_overrides.get(tool_name) {
        return *spec;
    }
    if server_name == EE_SERVER_NAME {
        return ee_proxy_classification(tool_name).unwrap_or_else(conservative_default);
    }
    conservative_default()
}

/// Whether `tool_name` belongs to the pinned ee proxy manifest.
#[must_use]
pub(crate) fn is_ee_proxy_tool(tool_name: &str) -> bool {
    !matches!(ee_mcp::side_effect_class(tool_name), EeProxySideEffectClass::Unknown)
}

/// Whether one resolved MCP tool is safe for the turn-scoped read cache.
///
/// Only allowlisted pure read tools from the pinned ee manifest qualify.
/// External servers, volatile reads, and unknown tools never do.
#[must_use]
pub(crate) fn is_cacheable_read_tool(server_name: &str, tool_name: &str) -> bool {
    server_name == EE_SERVER_NAME
        && is_ee_proxy_tool(tool_name)
        && ee_mcp::cacheable_read(tool_name)
}

fn ee_proxy_classification(tool_name: &str) -> Option<McpToolClassSpec> {
    if matches!(
        tool_name,
        "ee_web_search"
            | "ee_fetch_url"
            | "ee_browser_run_content"
            | "ee_browser_run_screenshot"
            | "ee_browser_run_markdown"
            | "ee_browser_run_scrape"
            | "ee_browser_run_json"
            | "ee_browser_run_links"
    ) {
        return Some(McpToolClassSpec {
            class: SideEffectClass::Read,
            subclass: Some(SideEffectSubclass::ExternalNetwork),
        });
    }
    let spec = match ee_mcp::side_effect_class(tool_name) {
        EeProxySideEffectClass::Read => READ,
        EeProxySideEffectClass::Write if tool_name == "ee_delete_path" => WRITE_DELETE,
        EeProxySideEffectClass::Write if tool_name == "ee_move_path" => WRITE_MOVE,
        EeProxySideEffectClass::Write
            if matches!(
                tool_name,
                "ee_create_text_file" | "ee_create_directory" | "ee_copy_path" | "ee_save_note"
            ) =>
        {
            WRITE
        }
        EeProxySideEffectClass::Write => WRITE_OVERWRITE,
        EeProxySideEffectClass::Execute => EXECUTE,
        EeProxySideEffectClass::Unknown => return None,
    };
    Some(spec)
}

const WRITE: McpToolClassSpec = McpToolClassSpec { class: SideEffectClass::Write, subclass: None };
const WRITE_DELETE: McpToolClassSpec =
    McpToolClassSpec { class: SideEffectClass::Write, subclass: Some(SideEffectSubclass::Delete) };
const WRITE_MOVE: McpToolClassSpec =
    McpToolClassSpec { class: SideEffectClass::Write, subclass: Some(SideEffectSubclass::Move) };
const WRITE_OVERWRITE: McpToolClassSpec = McpToolClassSpec {
    class: SideEffectClass::Write,
    subclass: Some(SideEffectSubclass::Overwrite),
};
const READ: McpToolClassSpec = McpToolClassSpec { class: SideEffectClass::Read, subclass: None };
const EXECUTE: McpToolClassSpec =
    McpToolClassSpec { class: SideEffectClass::Execute, subclass: None };

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> McpToolPolicy {
        McpToolPolicy::default()
    }

    #[test]
    fn web_context_tools_are_network_gated_reads() {
        for name in [
            "ee_web_search",
            "ee_fetch_url",
            "ee_browser_run_content",
            "ee_browser_run_screenshot",
            "ee_browser_run_markdown",
            "ee_browser_run_scrape",
            "ee_browser_run_json",
            "ee_browser_run_links",
        ] {
            let spec = classify_tool("ee", name, &policy());
            assert_eq!(spec.class, SideEffectClass::Read, "{name}");
            assert_eq!(spec.subclass, Some(SideEffectSubclass::ExternalNetwork), "{name}");
        }
    }

    #[test]
    fn only_allowlisted_ee_reads_are_cacheable() {
        for name in [
            "ee_read_text_file",
            "ee_read_buffer",
            "ee_list_directory",
            "ee_list_directory_all",
            "ee_search_files",
            "ee_search_files_all",
            "ee_search_text",
            "ee_search_text_regex",
            "ee_search_text_in_files",
        ] {
            assert!(is_cacheable_read_tool("ee", name), "{name}");
        }
        for name in [
            "ee_terminal_output",
            "ee_get_diagnostics",
            "ee_diagnostics",
            "ee_git_status",
            "ee_recall_workspace_facts",
            "ee_read_workspace_fact",
            "ee_list_workspace_facts",
            "ee_web_search",
            "ee_fetch_url",
            "ee_browser_run_content",
        ] {
            assert!(!is_cacheable_read_tool("ee", name), "{name}");
        }
        assert!(!is_cacheable_read_tool("external", "ee_read_text_file"));
        assert!(!is_cacheable_read_tool("external", "read.file"));
        assert!(!is_cacheable_read_tool("ee", "ee_unknown"));
    }

    #[test]
    fn git_tools_are_classified_as_reads() {
        for name in
            ["ee_git_status", "ee_git_log", "ee_git_diff", "ee_git_diff_staged", "ee_git_diff_file"]
        {
            let spec = classify_tool("ee", name, &policy());
            assert_eq!(spec.class, SideEffectClass::Read, "{name}");
            assert_eq!(spec.subclass, None, "{name}");
            assert!(is_ee_proxy_tool(name), "{name}");
        }
    }

    #[test]
    fn write_tools_keep_overwrite_subclass() {
        let spec = classify_tool("ee", "ee_overwrite_text_file", &policy());
        assert_eq!(spec.class, SideEffectClass::Write);
        assert_eq!(spec.subclass, Some(SideEffectSubclass::Overwrite));
    }

    #[test]
    fn create_and_copy_tools_have_no_destructive_subclass() {
        for name in ["ee_create_text_file", "ee_create_directory", "ee_copy_path"] {
            let spec = classify_tool("ee", name, &policy());
            assert_eq!(spec.class, SideEffectClass::Write, "{name}");
            assert_eq!(spec.subclass, None, "{name}");
        }
    }

    #[test]
    fn delete_and_move_tools_keep_destructive_subclasses() {
        assert_eq!(
            classify_tool("ee", "ee_delete_path", &policy()).subclass,
            Some(SideEffectSubclass::Delete)
        );
        assert_eq!(
            classify_tool("ee", "ee_move_path", &policy()).subclass,
            Some(SideEffectSubclass::Move)
        );
    }

    #[test]
    fn terminal_create_is_execute() {
        let spec = classify_tool("ee", "ee_terminal_create", &policy());
        assert_eq!(spec.class, SideEffectClass::Execute);
        assert_eq!(spec.subclass, None);
    }

    #[test]
    fn unknown_external_tools_default_to_conservative_write_overwrite() {
        let spec = classify_tool("external", "read.file", &policy());
        assert_eq!(spec, conservative_default());
        let spec = classify_tool("external", "any_tool", &policy());
        assert_eq!(spec, conservative_default());
    }

    #[test]
    fn unknown_ee_tools_also_fall_back_to_conservative() {
        let spec = classify_tool("ee", "ee_some_future_tool", &policy());
        assert_eq!(spec, conservative_default());
    }

    #[test]
    fn overrides_win_over_builtin_table_and_defaults() {
        let mut overridden = policy();
        overridden.classification_overrides.insert(
            "ee_overwrite_text_file".to_string(),
            McpToolClassSpec { class: SideEffectClass::Read, subclass: None },
        );
        overridden.classification_overrides.insert(
            "custom.tool".to_string(),
            McpToolClassSpec {
                class: SideEffectClass::Execute,
                subclass: Some(SideEffectSubclass::TerminalKill),
            },
        );
        assert_eq!(
            classify_tool("ee", "ee_overwrite_text_file", &overridden).class,
            SideEffectClass::Read
        );
        assert_eq!(
            classify_tool("external", "custom.tool", &overridden),
            McpToolClassSpec {
                class: SideEffectClass::Execute,
                subclass: Some(SideEffectSubclass::TerminalKill),
            }
        );
    }

    #[test]
    fn policy_defaults_fail_closed() {
        let policy = McpToolPolicy::default();
        assert!(policy.request_timeout_ms > 0);
        assert!(policy.classification_overrides.is_empty());
    }
}
