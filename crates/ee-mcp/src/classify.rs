//! ee-pinned tool manifest classification (MCP trust).
//!
//! The ee proxy tool set is an application-owned manifest: tool names,
//! argument schemas, and side-effect classes are pinned here, never derived
//! from agent input or server discovery.  Rule creation runs only after
//! classification succeeds; unknown tools and unknown side-effect classes
//! fail closed (prompt).

/// Side-effect class of one ee proxy tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideEffectClass {
    Read,
    Write,
    Execute,
    Unknown,
}

impl SideEffectClass {
    /// Machine-readable class name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SideEffectClass::Read => "read",
            SideEffectClass::Write => "write",
            SideEffectClass::Execute => "execute",
            SideEffectClass::Unknown => "unknown",
        }
    }
}

/// Schema version of the current ee tool manifest. Exact MCP rules match
/// this version; incompatible changes require a new tool name.
pub use crate::tool_governance::EE_TOOL_SCHEMA_VERSION;

/// Classifies one ee proxy tool from the canonical governance record. Tools
/// outside the record are `Unknown` and never qualify for trust.
#[must_use]
pub fn side_effect_class(tool: &str) -> SideEffectClass {
    crate::tool_governance::governance(tool)
        .map_or(SideEffectClass::Unknown, |entry| entry.side_effect)
}

/// Whether an ee tool is a pure, deterministic read that may be cached for
/// the duration of one turn.
///
/// This is an explicit allowlist: volatile read tools (terminal output, git,
/// diagnostics, workspace memory, web/browser, and unknown tools) are never
/// cacheable even though their side-effect class is `Read`.
#[must_use]
pub fn cacheable_read(tool: &str) -> bool {
    matches!(
        tool,
        "read_file"
            | "ee_read_text_file"
            | "ee_read_buffer"
            | "ee_list_directory"
            | "ee_list_directory_all"
            | "ee_search_files"
            | "ee_search_files_all"
            | "ee_search_text"
            | "ee_search_text_regex"
            | "ee_search_text_in_files"
    )
}

/// Whether an ee tool may be granted exact-invocation trust (Phase 3):
///
/// - side-effect class is `write` or `execute` (read rules arrive with the
///   workspace gate in phase 4),
/// - never `ee_terminal_create` (terminal creation uses command trust
///   only),
/// - the argument profile carries no file contents (the trust store never
///   persists file contents, secret-like values, or binary attachments).
///
/// Content-bearing writes and destructive filesystem operations are never
/// eligible. Unknown tools also fail closed.
#[must_use]
pub fn exact_trust_eligible(tool: &str) -> bool {
    matches!(tool, "ee_apply_code_action" | "ee_format_file" | "ee_rename_symbol")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_tools_classify_as_read() {
        for tool in [
            "ee_workspace_roots",
            "ee_list_directory",
            "ee_search_text",
            "ee_read_text_file",
            "ee_read_buffer",
            "ee_get_diagnostics",
            "ee_document_symbols",
            "ee_terminal_output",
            "ee_terminal_list",
            "ee_terminal_screen",
            "ee_terminal_wait",
            "ee_terminal_wait_activity",
            "ee_recall_workspace_facts",
            "ee_read_workspace_fact",
            "ee_list_workspace_facts",
            "ee_export_workspace_memory",
            "ee_diagnostics",
        ] {
            assert_eq!(side_effect_class(tool), SideEffectClass::Read, "{tool}");
        }
    }

    #[test]
    fn write_tools_classify_as_write() {
        for tool in [
            "ee_replace_text",
            "ee_apply_patch",
            "ee_create_text_file",
            "ee_overwrite_text_file",
            "ee_create_directory",
            "ee_delete_path",
            "ee_copy_path",
            "ee_move_path",
            "ee_apply_code_action",
            "ee_format_file",
            "ee_rename_symbol",
            "ee_write_text_file",
            "ee_save_note",
            "ee_update_note",
            "ee_delete_note",
            "ee_remember_workspace_fact",
            "ee_replace_workspace_fact",
            "ee_verify_workspace_fact",
            "ee_forget_workspace_fact",
            "ee_retract_workspace_fact",
            "ee_import_workspace_memory",
            "ee_clear_workspace_memory",
            "ee_terminal_resize",
        ] {
            assert_eq!(side_effect_class(tool), SideEffectClass::Write, "{tool}");
        }
    }

    #[test]
    fn terminal_tools_classify_as_execute() {
        for tool in [
            "ee_terminal_create",
            "ee_terminal_open",
            "ee_terminal_input",
            "ee_terminal_kill",
            "ee_terminal_release",
        ] {
            assert_eq!(side_effect_class(tool), SideEffectClass::Execute, "{tool}");
        }
    }

    #[test]
    fn unknown_tools_fail_closed() {
        assert_eq!(side_effect_class("ee_fetch_remote"), SideEffectClass::Unknown);
        assert_eq!(side_effect_class("some_server_tool"), SideEffectClass::Unknown);
        assert_eq!(side_effect_class(""), SideEffectClass::Unknown);
        assert_eq!(SideEffectClass::Unknown.as_str(), "unknown");
    }

    #[test]
    fn class_names_are_machine_readable() {
        assert_eq!(SideEffectClass::Read.as_str(), "read");
        assert_eq!(SideEffectClass::Write.as_str(), "write");
        assert_eq!(SideEffectClass::Execute.as_str(), "execute");
    }

    #[test]
    fn manifest_schema_version_is_eight() {
        assert_eq!(EE_TOOL_SCHEMA_VERSION, 9);
    }

    #[test]
    fn cacheable_read_allowlist_is_explicit() {
        for tool in [
            "read_file",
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
            assert!(cacheable_read(tool), "{tool} must be cacheable");
        }
        for tool in [
            "ee_terminal_output",
            "ee_terminal_screen",
            "ee_terminal_list",
            "ee_terminal_wait",
            "ee_terminal_wait_activity",
            "ee_get_diagnostics",
            "ee_diagnostics",
            "ee_git_status",
            "ee_git_log",
            "ee_git_diff",
            "ee_recall_workspace_facts",
            "ee_read_workspace_fact",
            "ee_list_workspace_facts",
            "ee_web_search",
            "ee_fetch_url",
            "ee_browser_run_content",
            "ee_read_buffer_lines",
            "ee_workspace_roots",
            "ee_document_symbols",
            "some_external_tool",
            "",
        ] {
            assert!(!cacheable_read(tool), "{tool} must not be cacheable");
        }
    }

    #[test]
    fn exact_trust_eligibility_is_restricted_to_persistable_write_tools() {
        for tool in ["ee_apply_code_action", "ee_format_file", "ee_rename_symbol"] {
            assert!(exact_trust_eligible(tool), "{tool} must be eligible");
            assert_eq!(side_effect_class(tool), SideEffectClass::Write, "{tool}");
        }
        // Content-bearing write tools never persist (file contents must
        // never reach the trust store).
        for tool in [
            "ee_write_text_file",
            "ee_create_text_file",
            "ee_overwrite_text_file",
            "ee_replace_text",
            "ee_apply_patch",
            "ee_create_directory",
            "ee_delete_path",
            "ee_copy_path",
            "ee_move_path",
        ] {
            assert!(!exact_trust_eligible(tool), "{tool} must not be eligible");
        }
        // Terminal creation uses command trust only.
        assert!(!exact_trust_eligible("ee_terminal_create"));
        assert!(!exact_trust_eligible("ee_terminal_open"));
        // Read tools wait for the phase 4 workspace gate.
        assert!(!exact_trust_eligible("ee_read_text_file"));
        assert!(!exact_trust_eligible("ee_list_directory"));
        // Unknown tools never qualify.
        assert!(!exact_trust_eligible("ee_mystery_tool"));
    }
}
