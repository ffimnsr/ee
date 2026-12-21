//! [`EeProxyBackend`]: the editor-host contract behind the ee MCP proxy.
use async_trait::async_trait;

use super::errors::unavailable_proxy_tool;
use super::*;

/// Backend implementing the editor operations the ee MCP proxy exposes.
///
/// Tool methods are async so asynchronous hosts (MCP-over-ACP, UI-thread
/// round trips) never pin blocking worker threads while waiting. The host
/// decides its own capability policy (which paths, which commands) and
/// applies it inside each method.
#[async_trait]
pub trait EeProxyBackend: Send + Sync + 'static {
    /// Configured workspace roots and active editor context.
    async fn workspace_roots(&self) -> Result<WorkspaceRootsResult, ProxyToolError>;

    /// Lists one directory level for `path` (absolute).
    async fn list_directory(&self, path: String) -> Result<ListDirectoryResult, ProxyToolError>;

    /// Lists one directory level including hidden and ignored entries.
    async fn list_directory_all(
        &self,
        path: String,
    ) -> Result<ListDirectoryAllResult, ProxyToolError>;

    /// Searches files by path/glob pattern across allowed roots.
    async fn search_files(&self, pattern: String) -> Result<SearchFilesResult, ProxyToolError>;

    /// Searches files including hidden and ignored paths.
    async fn search_files_all(
        &self,
        pattern: String,
    ) -> Result<SearchFilesAllResult, ProxyToolError>;

    /// Searches file text literally and case-sensitively across allowed roots.
    async fn search_text(&self, query: String) -> Result<SearchTextResult, ProxyToolError>;

    /// Searches file text with a regex across allowed roots. `file_glob`
    /// optionally restricts matching to files whose path matches the glob
    /// (`None` searches all files).
    async fn search_text_regex(
        &self,
        pattern: String,
        file_glob: Option<String>,
    ) -> Result<SearchTextResult, ProxyToolError>;

    /// Searches a configured public index. Default implementation fails closed.
    async fn web_search(
        &self,
        request: WebSearchRequest,
    ) -> Result<WebSearchResult, ProxyToolError> {
        let _ = request;
        Err(WebToolError::new(
            WebToolErrorCode::WebSearchUnavailable,
            "no configured web search backend",
        )
        .into())
    }

    /// Fetches configured public text content. Default implementation fails closed.
    async fn fetch_url(&self, request: FetchUrlRequest) -> Result<FetchUrlResult, ProxyToolError> {
        let _ = request;
        Err(WebToolError::new(
            WebToolErrorCode::WebDisabled,
            "web fetching is unavailable in this proxy mode",
        )
        .into())
    }

    /// Runs one configured browser read operation. Default implementation fails closed.
    async fn browser_run(
        &self,
        request: BrowserRunRequest,
    ) -> Result<BrowserRunResult, ProxyToolError> {
        let _ = request;
        Err(WebToolError::new(
            WebToolErrorCode::WebDisabled,
            "browser runs are unavailable in this proxy mode",
        )
        .into())
    }

    /// Searches file text literally and case-sensitively inside glob-matched files.
    async fn search_text_in_files(
        &self,
        query: String,
        file_glob: String,
    ) -> Result<SearchTextResult, ProxyToolError>;

    /// Replaces exactly one literal match in `path` through buffer/save semantics.
    async fn replace_text(
        &self,
        path: String,
        old_text: String,
        new_text: String,
    ) -> Result<EditTextResult, ProxyToolError>;

    /// Applies multiple literal text edits to `path` through buffer/save semantics.
    async fn apply_patch(
        &self,
        path: String,
        edits: Vec<TextEdit>,
    ) -> Result<EditTextResult, ProxyToolError>;

    /// Creates a new text file and fails when it already exists.
    async fn create_text_file(
        &self,
        path: String,
        content: String,
    ) -> Result<EditTextResult, ProxyToolError>;

    /// Overwrites an existing text file through buffer/save semantics.
    async fn overwrite_text_file(
        &self,
        path: String,
        content: String,
    ) -> Result<EditTextResult, ProxyToolError>;

    /// Creates a directory, including missing parents. Default fails closed.
    async fn create_directory(&self, path: String) -> Result<FilesystemResult, ProxyToolError> {
        let _ = path;
        unavailable_proxy_tool("filesystem writes")
    }

    /// Deletes a file or directory recursively. Default fails closed.
    async fn delete_path(&self, path: String) -> Result<FilesystemResult, ProxyToolError> {
        let _ = path;
        unavailable_proxy_tool("filesystem writes")
    }

    /// Copies a file or directory recursively. Default fails closed.
    async fn copy_path(
        &self,
        source_path: String,
        destination_path: String,
    ) -> Result<FilesystemResult, ProxyToolError> {
        let _ = (source_path, destination_path);
        unavailable_proxy_tool("filesystem writes")
    }

    /// Moves or renames a file or directory. Default fails closed.
    async fn move_path(
        &self,
        source_path: String,
        destination_path: String,
    ) -> Result<FilesystemResult, ProxyToolError> {
        let _ = (source_path, destination_path);
        unavailable_proxy_tool("filesystem writes")
    }

    /// Reads current buffer content, including unsaved changes when open.
    async fn read_buffer(&self, path: String) -> Result<String, ProxyToolError>;

    /// Reads a bounded line window from the current buffer content.
    async fn read_buffer_lines(
        &self,
        path: String,
        line: u32,
        limit: u32,
    ) -> Result<String, ProxyToolError>;

    /// Summaries of currently open editor buffers.
    async fn open_buffers(&self) -> Result<OpenBuffersResult, ProxyToolError>;

    /// Returns bounded workspace diagnostics from editor/LSP state.
    async fn get_diagnostics(&self) -> Result<DiagnosticsResult, ProxyToolError>;

    /// Returns bounded diagnostics for one file from editor/LSP state.
    async fn get_file_diagnostics(&self, path: String)
    -> Result<DiagnosticsResult, ProxyToolError>;

    /// Returns bounded document symbols for one file.
    async fn document_symbols(&self, path: String)
    -> Result<DocumentSymbolsResult, ProxyToolError>;

    /// Returns bounded references for the symbol at `path:line:character`.
    async fn references(
        &self,
        path: String,
        line: u32,
        character: u32,
    ) -> Result<ReferencesResult, ProxyToolError>;

    /// Lists available code actions at `path:line:character` without applying them.
    async fn list_code_actions(
        &self,
        path: String,
        line: u32,
        character: u32,
    ) -> Result<CodeActionsResult, ProxyToolError>;

    /// Applies one previously listed code action through buffer/save semantics.
    async fn apply_code_action(
        &self,
        path: String,
        action_id: String,
    ) -> Result<EditTextResult, ProxyToolError>;

    /// Formats one file through LSP/editor formatting and buffer/save semantics.
    async fn format_file(&self, path: String) -> Result<EditTextResult, ProxyToolError>;

    /// Previews planned rename edits without applying them.
    async fn preview_rename_symbol(
        &self,
        path: String,
        line: u32,
        character: u32,
        new_name: String,
    ) -> Result<RenamePreviewResult, ProxyToolError>;

    /// Applies a rename through buffer/save semantics after validation.
    async fn rename_symbol(
        &self,
        path: String,
        line: u32,
        character: u32,
        new_name: String,
    ) -> Result<WorkspaceEditResult, ProxyToolError>;

    /// Reads `path` (absolute) and returns the file text.
    ///
    /// `line` (1-based) and `limit` are optional line-window hints; the host
    /// decides how strictly to honor them.
    async fn read_text_file(
        &self,
        path: String,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String, ProxyToolError>;

    /// Writes `content` to `path` (absolute).
    async fn write_text_file(&self, path: String, content: String) -> Result<(), ProxyToolError>;

    /// Starts a terminal running `command` with `args` in `cwd` and `env`.
    ///
    /// Returns the terminal id.
    async fn terminal_create(
        &self,
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
        env: Vec<(String, String)>,
    ) -> Result<String, ProxyToolError>;

    /// Returns the bounded retained output for a terminal owned by this proxy session.
    async fn terminal_output(
        &self,
        terminal_id: String,
    ) -> Result<TerminalOutputResult, ProxyToolError>;

    /// Returns retained chunks after `since_seq` for a terminal owned by this proxy session.
    async fn terminal_output_since(
        &self,
        terminal_id: String,
        since_seq: u64,
    ) -> Result<TerminalOutputResult, ProxyToolError> {
        let _ = (terminal_id, since_seq);
        Err(ProxyToolError {
            message: String::from("incremental terminal output is unavailable in this proxy mode"),
            is_permission_denied: false,
        })
    }

    /// Waits using the host default timeout for a terminal owned by this proxy session.
    async fn terminal_wait(
        &self,
        terminal_id: String,
    ) -> Result<TerminalWaitResult, ProxyToolError>;

    /// Waits for at most `timeout_ms` for a terminal owned by this proxy session.
    async fn terminal_wait_long(
        &self,
        terminal_id: String,
        timeout_ms: u64,
    ) -> Result<TerminalWaitResult, ProxyToolError> {
        let _ = (terminal_id, timeout_ms);
        Err(ProxyToolError {
            message: String::from("long terminal waits are unavailable in this proxy mode"),
            is_permission_denied: false,
        })
    }

    /// Kills a terminal owned by this proxy session.
    async fn terminal_kill(&self, terminal_id: String) -> Result<(), ProxyToolError>;

    /// Releases a terminal owned by this proxy session.
    async fn terminal_release(&self, terminal_id: String) -> Result<(), ProxyToolError>;

    /// Opens one interactive PTY session owned by this proxy connection.
    async fn terminal_open(&self, request: TerminalOpenParams) -> Result<String, ProxyToolError> {
        let _ = request;
        Err(ProxyToolError {
            message: String::from("interactive terminals are unavailable in this proxy mode"),
            is_permission_denied: false,
        })
    }

    /// Lists bounded command and PTY terminals owned by this proxy connection.
    async fn terminal_list(&self) -> Result<TerminalListResult, ProxyToolError> {
        Err(ProxyToolError {
            message: String::from("terminal listing is unavailable in this proxy mode"),
            is_permission_denied: false,
        })
    }

    /// Writes bounded raw UTF-8 input to one owned PTY terminal.
    async fn terminal_input(
        &self,
        terminal_id: String,
        input: String,
    ) -> Result<TerminalInputResult, ProxyToolError> {
        let _ = (terminal_id, input);
        Err(ProxyToolError {
            message: String::from("terminal input is unavailable in this proxy mode"),
            is_permission_denied: false,
        })
    }

    /// Resizes one owned PTY terminal with clamped geometry.
    async fn terminal_resize(
        &self,
        terminal_id: String,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalResizeResult, ProxyToolError> {
        let _ = (terminal_id, cols, rows);
        Err(ProxyToolError {
            message: String::from("terminal resize is unavailable in this proxy mode"),
            is_permission_denied: false,
        })
    }

    /// Returns one bounded rendered screen snapshot for an owned PTY terminal.
    async fn terminal_screen(
        &self,
        terminal_id: String,
    ) -> Result<TerminalScreenResult, ProxyToolError> {
        let _ = terminal_id;
        Err(ProxyToolError {
            message: String::from("terminal screen snapshots are unavailable in this proxy mode"),
            is_permission_denied: false,
        })
    }

    /// Waits for bounded PTY output, screen, exit, or timeout activity.
    async fn terminal_wait_activity(
        &self,
        terminal_id: String,
        timeout_ms: u64,
        after_seq: Option<u64>,
        after_revision: Option<u64>,
    ) -> Result<TerminalWaitActivityResult, ProxyToolError> {
        let _ = (terminal_id, timeout_ms, after_seq, after_revision);
        Err(ProxyToolError {
            message: String::from("terminal activity waits are unavailable in this proxy mode"),
            is_permission_denied: false,
        })
    }

    /// Returns bounded repository status for active workspace context.
    async fn git_status(&self) -> Result<GitStatusResult, ProxyToolError> {
        Err(ProxyToolError {
            message: String::from("Git status is unavailable in this proxy mode"),
            is_permission_denied: false,
        })
    }

    /// Returns bounded recent commit history for active workspace context.
    async fn git_log(&self, limit: Option<u32>) -> Result<GitLogResult, ProxyToolError> {
        let _ = limit;
        Err(ProxyToolError {
            message: String::from("Git log is unavailable in this proxy mode"),
            is_permission_denied: false,
        })
    }

    /// Returns bounded unstaged unified diff for active workspace context.
    async fn git_diff(&self) -> Result<GitDiffResult, ProxyToolError> {
        Err(ProxyToolError {
            message: String::from("Git diff is unavailable in this proxy mode"),
            is_permission_denied: false,
        })
    }

    /// Returns bounded staged unified diff for active workspace context.
    async fn git_diff_staged(&self) -> Result<GitDiffResult, ProxyToolError> {
        Err(ProxyToolError {
            message: String::from("Git staged diff is unavailable in this proxy mode"),
            is_permission_denied: false,
        })
    }

    /// Returns bounded unstaged unified diff for one absolute workspace file.
    async fn git_diff_file(&self, path: String) -> Result<GitDiffResult, ProxyToolError> {
        let _ = path;
        Err(ProxyToolError {
            message: String::from("Git file diff is unavailable in this proxy mode"),
            is_permission_denied: false,
        })
    }

    /// Returns SCM state merged with editor dirty/saved state.
    async fn changed_files(&self) -> Result<ChangedFilesResult, ProxyToolError> {
        Err(ProxyToolError {
            message: String::from("Changed-file context is unavailable in this proxy mode"),
            is_permission_denied: false,
        })
    }

    /// Returns bounded review context without running commands or tests.
    async fn review_context(&self) -> Result<ReviewContextResult, ProxyToolError> {
        Err(ProxyToolError {
            message: String::from("Review context is unavailable in this proxy mode"),
            is_permission_denied: false,
        })
    }

    /// Returns a host-owned, transport-safe turn evidence summary.
    ///
    /// The serialized value must contain only the existing redacted
    /// `TurnEvidenceSummary` fields. Implementations must reject unknown,
    /// stale, foreign, or ambiguous session/turn targets rather than
    /// fabricating a summary.
    async fn turn_evidence_summary(
        &self,
        session_id: Option<String>,
        turn_id: Option<u64>,
    ) -> Result<serde_json::Value, ProxyToolError> {
        let _ = (session_id, turn_id);
        Err(ProxyToolError {
            message: String::from(
                "evidence_unavailable: turn evidence is unavailable in this proxy mode",
            ),
            is_permission_denied: false,
        })
    }

    /// Whether this backend currently has a host-owned evidence summary.
    ///
    /// Evidence tool discovery stays unavailable until this is true, so callers
    /// cannot infer session state from an otherwise empty turn ledger.
    fn exposes_turn_evidence_summary(&self) -> bool {
        true
    }

    /// Returns bounded workspace-local instructions and safe config summaries.
    async fn project_instructions(&self) -> Result<ProjectInstructionsResult, ProxyToolError> {
        unavailable_proxy_tool("Project instructions")
    }

    /// Stores one validated, non-secret note for this proxy connection scope.
    async fn save_note(
        &self,
        key: String,
        content: String,
    ) -> Result<SessionNoteResult, ProxyToolError> {
        let _ = (key, content);
        unavailable_proxy_tool("Session notes")
    }

    /// Returns bounded notes for this proxy connection scope.
    async fn read_notes(&self) -> Result<SessionNotesResult, ProxyToolError> {
        unavailable_proxy_tool("Session notes")
    }

    /// Returns one bounded note for this proxy connection scope.
    async fn read_note(&self, key: String) -> Result<SessionNoteResult, ProxyToolError> {
        let _ = key;
        unavailable_proxy_tool("Session notes")
    }

    /// Replaces the content of an existing note; missing keys fail closed.
    async fn update_note(
        &self,
        key: String,
        content: String,
    ) -> Result<SessionNoteResult, ProxyToolError> {
        let _ = (key, content);
        unavailable_proxy_tool("Session notes")
    }

    /// Deletes one existing note; missing keys fail closed.
    async fn delete_note(&self, key: String) -> Result<SessionNoteDeletion, ProxyToolError> {
        let _ = key;
        unavailable_proxy_tool("Session notes")
    }

    /// Persists one approved workspace fact. Default implementation fails closed.
    async fn remember_workspace_fact(
        &self,
        key: String,
        value: String,
    ) -> Result<WorkspaceFactMutationResult, ProxyToolError> {
        let _ = (key, value);
        unavailable_proxy_tool("Workspace memory")
    }

    /// Replaces one approved workspace fact under the same key. Default implementation fails closed.
    async fn replace_workspace_fact(
        &self,
        key: String,
        value: String,
    ) -> Result<WorkspaceFactMutationResult, ProxyToolError> {
        let _ = (key, value);
        unavailable_proxy_tool("Workspace memory")
    }

    /// Promotes one exact host-evidence-derived fact after required approval.
    async fn verify_workspace_fact(
        &self,
        session_id: String,
        turn_id: u64,
        key: String,
    ) -> Result<WorkspaceFactMutationResult, ProxyToolError> {
        let _ = (session_id, turn_id, key);
        unavailable_proxy_tool("Workspace memory verification")
    }

    /// Recalls bounded workspace facts as untrusted data. Default implementation fails closed.
    async fn recall_workspace_facts(
        &self,
        query: String,
    ) -> Result<WorkspaceFactsResult, ProxyToolError> {
        let _ = query;
        unavailable_proxy_tool("Workspace memory")
    }

    /// Reads one workspace fact by exact key. Default implementation fails closed.
    async fn read_workspace_fact(&self, key: String) -> Result<WorkspaceFact, ProxyToolError> {
        let _ = key;
        unavailable_proxy_tool("Workspace memory")
    }

    /// Forgets one approved workspace fact by exact key. Default implementation fails closed.
    async fn forget_workspace_fact(
        &self,
        key: String,
    ) -> Result<WorkspaceFactMutationResult, ProxyToolError> {
        let _ = key;
        unavailable_proxy_tool("Workspace memory")
    }

    /// Lists bounded active workspace facts. Default implementation fails closed.
    async fn list_workspace_facts(
        &self,
        limit: u32,
    ) -> Result<WorkspaceFactsResult, ProxyToolError> {
        let _ = limit;
        unavailable_proxy_tool("Workspace memory")
    }

    /// Retracts one approved active workspace fact. Default implementation fails closed.
    async fn retract_workspace_fact(
        &self,
        key: String,
    ) -> Result<WorkspaceFactMutationResult, ProxyToolError> {
        let _ = key;
        unavailable_proxy_tool("Workspace memory")
    }

    /// Exports bounded workspace memory. Default implementation fails closed.
    async fn export_workspace_memory(
        &self,
        include_values: bool,
    ) -> Result<serde_json::Value, ProxyToolError> {
        let _ = include_values;
        unavailable_proxy_tool("Workspace memory")
    }

    /// Imports one bounded versioned workspace-memory export. Default fails closed.
    async fn import_workspace_memory(
        &self,
        export_json: String,
    ) -> Result<serde_json::Value, ProxyToolError> {
        let _ = export_json;
        unavailable_proxy_tool("Workspace memory")
    }

    /// Clears approved workspace memory. Default implementation fails closed.
    async fn clear_workspace_memory(&self) -> Result<serde_json::Value, ProxyToolError> {
        unavailable_proxy_tool("Workspace memory")
    }

    /// Returns known file edges from an optional dependency index.
    async fn file_dependency_map(
        &self,
        path: String,
    ) -> Result<FileDependencyMapResult, ProxyToolError> {
        let _ = path;
        unavailable_proxy_tool("File dependency map")
    }

    /// Returns bounded Tree-sitter dependency facts for one symbol position.
    async fn symbol_dependency_map(
        &self,
        path: String,
        line: u32,
        character: u32,
    ) -> Result<SymbolDependencyMapResult, ProxyToolError> {
        let _ = (path, line, character);
        Err(ProxyToolError {
            message: String::from(
                "dependency_index_unavailable: symbol dependency map unavailable in this proxy mode",
            ),
            is_permission_denied: false,
        })
    }

    /// Whether tool dispatch must run on a blocking worker because this
    /// backend blocks inside its async methods (for example synchronous socket
    /// I/O). Async hosts such as the MCP-over-ACP proxy return `false`.
    fn requires_blocking_dispatch(&self) -> bool {
        true
    }

    /// Optional exact supported-tool profile. `None` means every stable tool is supported.
    /// Hosts use this to avoid advertising partial implementations as complete.
    fn supported_tools(&self) -> Option<Vec<String>> {
        None
    }

    /// Recent stderr/diagnostic lines, bounded; never contains secrets.
    fn diagnostics(&self) -> Vec<String>;
}
