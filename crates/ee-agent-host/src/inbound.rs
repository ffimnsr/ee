//! Agent-to-client request surface: typed inbound requests and the handler
//! trait bridges (Phase 4) implement.
//!
//! The host dispatches every agent-to-client file, terminal, and elicitation
//! request to exactly one [`ClientRequestHandler`].  Handlers are UI-free and
//! run inside the connection task; they must never block the event loop
//! (slow work belongs in spawned tasks).  `session/request_permission` is not
//! part of this surface — it is answered by the host's permission broker
//! directly.
//!
//! Fail-closed rule: a handler that does not advertise a capability through
//! [`ClientRequestHandler::capabilities`] causes the host to answer the
//! request with a typed error before the handler is invoked.

use ee_agent_protocol::{
    CreateElicitationRequest, CreateElicitationResponse, CreateTerminalRequest,
    CreateTerminalResponse, KillTerminalRequest, KillTerminalResponse, ReadTextFileRequest,
    ReadTextFileResponse, ReleaseTerminalRequest, ReleaseTerminalResponse, SessionId,
    TerminalOutputRequest, TerminalOutputResponse, WaitForTerminalExitRequest,
    WaitForTerminalExitResponse, WriteTextFileRequest, WriteTextFileResponse,
};

use crate::error::AgentError;
use ee_agent_protocol::{
    ELICITATION_CREATE_METHOD_NAME, FS_READ_TEXT_FILE_METHOD_NAME, FS_WRITE_TEXT_FILE_METHOD_NAME,
    TERMINAL_CREATE_METHOD_NAME, TERMINAL_KILL_METHOD_NAME, TERMINAL_OUTPUT_METHOD_NAME,
    TERMINAL_RELEASE_METHOD_NAME, TERMINAL_WAIT_FOR_EXIT_METHOD_NAME,
};

/// Which client-side capabilities a handler implements.  The host advertises
/// exactly these in the ACP `initialize` request and rejects inbound
/// requests for unadvertised capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HandlerCapabilities {
    /// `fs/read_text_file`
    pub fs_read: bool,
    /// `fs/write_text_file`
    pub fs_write: bool,
    /// `terminal/create`, `terminal/output`, `terminal/wait_for_exit`,
    /// `terminal/kill`, `terminal/release`
    pub terminal: bool,
    /// `elicitation/create` with form mode
    pub elicitation_form: bool,
    /// `elicitation/create` with url mode
    pub elicitation_url: bool,
    /// `clientCapabilities.session.configOptions.boolean`
    pub session_config_boolean: bool,
    /// Proxy-only ee MCP discovery tools (`_ee/*` local bridge methods).
    pub proxy_discovery: bool,
    /// Proxy web-context tools (`_ee/web_search`, `_ee/fetch_url`,
    /// `_ee/browser_run`) backed by trusted `[agents.web_context]` config.
    pub web_context: bool,
    /// Host UI can approve durable workspace-memory mutations.
    pub workspace_memory_mutation_approval: bool,
}

impl HandlerCapabilities {
    /// No capabilities (default handler; every inbound request fails closed).
    #[must_use]
    pub const fn none() -> Self {
        Self {
            fs_read: false,
            fs_write: false,
            terminal: false,
            elicitation_form: false,
            elicitation_url: false,
            session_config_boolean: false,
            proxy_discovery: false,
            web_context: false,
            workspace_memory_mutation_approval: false,
        }
    }

    /// All file, terminal, and elicitation capabilities (used by tests).
    #[must_use]
    pub const fn all() -> Self {
        Self {
            fs_read: true,
            fs_write: true,
            terminal: true,
            elicitation_form: true,
            elicitation_url: true,
            session_config_boolean: true,
            proxy_discovery: true,
            web_context: true,
            workspace_memory_mutation_approval: true,
        }
    }

    /// Whether this capability set covers `method`.
    #[must_use]
    pub fn supports(&self, method: &str) -> bool {
        match method {
            FS_READ_TEXT_FILE_METHOD_NAME => self.fs_read,
            FS_WRITE_TEXT_FILE_METHOD_NAME => self.fs_write,
            TERMINAL_CREATE_METHOD_NAME
            | TERMINAL_OUTPUT_METHOD_NAME
            | TERMINAL_WAIT_FOR_EXIT_METHOD_NAME
            | TERMINAL_KILL_METHOD_NAME
            | TERMINAL_RELEASE_METHOD_NAME
            | "_ee/terminal_output"
            | "_ee/terminal_create"
            | "_ee/terminal_wait"
            | "_ee/terminal_kill"
            | "_ee/terminal_release"
            | "_ee/terminal_open"
            | "_ee/terminal_list"
            | "_ee/terminal_input"
            | "_ee/terminal_resize"
            | "_ee/terminal_screen"
            | "_ee/terminal_wait_activity"
            | "_ee/terminal_connection_closed" => self.terminal,
            ELICITATION_CREATE_METHOD_NAME => self.elicitation_form || self.elicitation_url,
            "_ee/approve_workspace_memory_mutation" => self.workspace_memory_mutation_approval,
            "_ee/web_search" | "_ee/fetch_url" | "_ee/browser_run" => self.web_context,
            "_ee/workspace_roots"
            | "_ee/list_directory"
            | "_ee/list_directory_all"
            | "_ee/search_files"
            | "_ee/search_files_all"
            | "_ee/search_text"
            | "_ee/search_text_regex"
            | "_ee/search_text_in_files"
            | "_ee/replace_text"
            | "_ee/apply_patch"
            | "_ee/create_text_file"
            | "_ee/overwrite_text_file"
            | "_ee/create_directory"
            | "_ee/delete_path"
            | "_ee/copy_path"
            | "_ee/move_path"
            | "_ee/read_buffer"
            | "_ee/read_buffer_lines"
            | "_ee/open_buffers"
            | "_ee/get_diagnostics"
            | "_ee/get_file_diagnostics"
            | "_ee/document_symbols"
            | "_ee/references"
            | "_ee/list_code_actions"
            | "_ee/apply_code_action"
            | "_ee/format_file"
            | "_ee/preview_rename_symbol"
            | "_ee/rename_symbol"
            | "_ee/git_status"
            | "_ee/git_log"
            | "_ee/git_diff"
            | "_ee/git_diff_staged"
            | "_ee/git_diff_file"
            | "_ee/changed_files"
            | "_ee/review_context"
            | "_ee/project_instructions"
            | "_ee/save_note"
            | "_ee/read_notes"
            | "_ee/read_note"
            | "_ee/file_dependency_map"
            | "_ee/symbol_dependency_map" => self.proxy_discovery,
            _ => false,
        }
    }

    /// Whether this capability set covers one fully-typed request.
    #[must_use]
    pub fn supports_request(&self, request: &ClientRequest) -> bool {
        match request {
            ClientRequest::CreateElicitation(request) => match &request.mode {
                ee_agent_protocol::ElicitationMode::Form(_) => self.elicitation_form,
                ee_agent_protocol::ElicitationMode::Url(_) => self.elicitation_url,
                _ => false,
            },
            other => self.supports(other.method()),
        }
    }
}

/// One agent-to-client request the host forwards to the handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyTextEdit {
    pub old_text: String,
    pub new_text: String,
}

/// Durable workspace-memory mutation requiring explicit user approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceMemoryMutationOperation {
    Remember,
    Replace,
    Verify,
    Forget,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClientRequest {
    /// Approval request contains operation and key only. Fact value never crosses this boundary.
    ApproveWorkspaceMemoryMutation {
        operation: WorkspaceMemoryMutationOperation,
        key: String,
    },
    ProxyWorkspaceRoots,
    ProxyListDirectory {
        path: String,
    },
    ProxyListDirectoryAll {
        path: String,
    },
    ProxySearchFiles {
        pattern: String,
    },
    ProxySearchFilesAll {
        pattern: String,
    },
    ProxySearchText {
        query: String,
    },
    ProxySearchTextRegex {
        pattern: String,
        file_glob: Option<String>,
    },
    ProxySearchTextInFiles {
        query: String,
        file_glob: String,
    },
    ProxyReplaceText {
        path: String,
        old_text: String,
        new_text: String,
    },
    ProxyApplyPatch {
        path: String,
        edits: Vec<ProxyTextEdit>,
    },
    ProxyCreateTextFile {
        path: String,
        content: String,
    },
    ProxyOverwriteTextFile {
        path: String,
        content: String,
    },
    ProxyCreateDirectory {
        path: String,
    },
    ProxyDeletePath {
        path: String,
    },
    ProxyCopyPath {
        source_path: String,
        destination_path: String,
    },
    ProxyMovePath {
        source_path: String,
        destination_path: String,
    },
    ProxyReadBuffer {
        path: String,
    },
    ProxyReadBufferLines {
        path: String,
        line: u32,
        limit: u32,
    },
    ProxyOpenBuffers,
    ProxyGetDiagnostics,
    ProxyGetFileDiagnostics {
        path: String,
    },
    ProxyDocumentSymbols {
        path: String,
    },
    ProxyReferences {
        path: String,
        line: u32,
        character: u32,
    },
    ProxyListCodeActions {
        path: String,
        line: u32,
        character: u32,
    },
    ProxyApplyCodeAction {
        path: String,
        action_id: String,
    },
    ProxyFormatFile {
        path: String,
    },
    ProxyPreviewRenameSymbol {
        path: String,
        line: u32,
        character: u32,
        new_name: String,
    },
    ProxyRenameSymbol {
        path: String,
        line: u32,
        character: u32,
        new_name: String,
    },
    ProxyGitStatus,
    ProxyGitLog {
        limit: Option<u32>,
    },
    ProxyGitDiff,
    ProxyGitDiffStaged,
    ProxyGitDiffFile {
        path: String,
    },
    ProxyChangedFiles,
    ProxyReviewContext,
    ProxyProjectInstructions,
    ProxySaveNote {
        scope: String,
        key: String,
        content: String,
    },
    ProxyReadNotes {
        scope: String,
    },
    ProxyReadNote {
        scope: String,
        key: String,
    },
    ProxyUpdateNote {
        scope: String,
        key: String,
        content: String,
    },
    ProxyDeleteNote {
        scope: String,
        key: String,
    },
    ProxyFileDependencyMap {
        path: String,
    },
    ProxySymbolDependencyMap {
        path: String,
        line: u32,
        character: u32,
    },
    ProxyWebSearch {
        query: String,
        /// Opaque MCP logical-connection identity; never agent controlled.
        scope: String,
    },
    ProxyFetchUrl {
        url: String,
        /// Opaque MCP logical-connection identity; never agent controlled.
        scope: String,
    },
    ProxyBrowserRun {
        request: ee_mcp::BrowserRunRequest,
        /// Opaque MCP logical-connection identity; never agent controlled.
        scope: String,
    },
    /// Internal MCP proxy request. Unlike ACP `terminal/output`, returns the
    /// proxy's structured terminal-output schema in `ProxyValue`.
    ProxyTerminalOutput(TerminalOutputRequest),
    /// Internal MCP proxy command-terminal requests; scoped to the proxy
    /// connection identity so the editor resolves the owning session.
    ProxyTerminalCreate(CreateTerminalRequest),
    ProxyTerminalWait(WaitForTerminalExitRequest),
    ProxyTerminalKill(KillTerminalRequest),
    ProxyTerminalRelease(ReleaseTerminalRequest),
    /// Internal MCP proxy PTY open request; scoped to the owning ACP session
    /// or proxy connection identity in `session_id`.
    ProxyTerminalOpen {
        session_id: SessionId,
        request: ee_mcp::TerminalOpenParams,
    },
    ProxyTerminalList {
        session_id: SessionId,
    },
    ProxyTerminalInput {
        session_id: SessionId,
        terminal_id: String,
        input: String,
    },
    ProxyTerminalResize {
        session_id: SessionId,
        terminal_id: String,
        cols: u16,
        rows: u16,
    },
    ProxyTerminalScreen {
        session_id: SessionId,
        terminal_id: String,
    },
    ProxyTerminalWaitActivity {
        session_id: SessionId,
        terminal_id: String,
        timeout_ms: u64,
        after_seq: Option<u64>,
        after_revision: Option<u64>,
    },
    /// Internal cleanup when one MCP-over-ACP proxy connection closes.
    ProxyTerminalConnectionClosed {
        session_id: SessionId,
    },
    ReadTextFile(ReadTextFileRequest),
    WriteTextFile(WriteTextFileRequest),
    CreateTerminal(CreateTerminalRequest),
    TerminalOutput(TerminalOutputRequest),
    WaitForTerminalExit(WaitForTerminalExitRequest),
    KillTerminal(KillTerminalRequest),
    ReleaseTerminal(ReleaseTerminalRequest),
    CreateElicitation(CreateElicitationRequest),
}

impl ClientRequest {
    /// The JSON-RPC method name of this request.
    #[must_use]
    pub fn method(&self) -> &'static str {
        match self {
            Self::ApproveWorkspaceMemoryMutation { .. } => "_ee/approve_workspace_memory_mutation",
            Self::ProxyWorkspaceRoots => "_ee/workspace_roots",
            Self::ProxyListDirectory { .. } => "_ee/list_directory",
            Self::ProxyListDirectoryAll { .. } => "_ee/list_directory_all",
            Self::ProxySearchFiles { .. } => "_ee/search_files",
            Self::ProxySearchFilesAll { .. } => "_ee/search_files_all",
            Self::ProxySearchText { .. } => "_ee/search_text",
            Self::ProxySearchTextRegex { .. } => "_ee/search_text_regex",
            Self::ProxySearchTextInFiles { .. } => "_ee/search_text_in_files",
            Self::ProxyReplaceText { .. } => "_ee/replace_text",
            Self::ProxyApplyPatch { .. } => "_ee/apply_patch",
            Self::ProxyCreateTextFile { .. } => "_ee/create_text_file",
            Self::ProxyOverwriteTextFile { .. } => "_ee/overwrite_text_file",
            Self::ProxyCreateDirectory { .. } => "_ee/create_directory",
            Self::ProxyDeletePath { .. } => "_ee/delete_path",
            Self::ProxyCopyPath { .. } => "_ee/copy_path",
            Self::ProxyMovePath { .. } => "_ee/move_path",
            Self::ProxyReadBuffer { .. } => "_ee/read_buffer",
            Self::ProxyReadBufferLines { .. } => "_ee/read_buffer_lines",
            Self::ProxyOpenBuffers => "_ee/open_buffers",
            Self::ProxyGetDiagnostics => "_ee/get_diagnostics",
            Self::ProxyGetFileDiagnostics { .. } => "_ee/get_file_diagnostics",
            Self::ProxyDocumentSymbols { .. } => "_ee/document_symbols",
            Self::ProxyReferences { .. } => "_ee/references",
            Self::ProxyListCodeActions { .. } => "_ee/list_code_actions",
            Self::ProxyApplyCodeAction { .. } => "_ee/apply_code_action",
            Self::ProxyFormatFile { .. } => "_ee/format_file",
            Self::ProxyPreviewRenameSymbol { .. } => "_ee/preview_rename_symbol",
            Self::ProxyRenameSymbol { .. } => "_ee/rename_symbol",
            Self::ProxyGitStatus => "_ee/git_status",
            Self::ProxyGitLog { .. } => "_ee/git_log",
            Self::ProxyGitDiff => "_ee/git_diff",
            Self::ProxyGitDiffStaged => "_ee/git_diff_staged",
            Self::ProxyGitDiffFile { .. } => "_ee/git_diff_file",
            Self::ProxyChangedFiles => "_ee/changed_files",
            Self::ProxyReviewContext => "_ee/review_context",
            Self::ProxyProjectInstructions => "_ee/project_instructions",
            Self::ProxySaveNote { .. } => "_ee/save_note",
            Self::ProxyReadNotes { .. } => "_ee/read_notes",
            Self::ProxyReadNote { .. } => "_ee/read_note",
            Self::ProxyUpdateNote { .. } => "_ee/update_note",
            Self::ProxyDeleteNote { .. } => "_ee/delete_note",
            Self::ProxyFileDependencyMap { .. } => "_ee/file_dependency_map",
            Self::ProxySymbolDependencyMap { .. } => "_ee/symbol_dependency_map",
            Self::ProxyWebSearch { .. } => "_ee/web_search",
            Self::ProxyFetchUrl { .. } => "_ee/fetch_url",
            Self::ProxyBrowserRun { .. } => "_ee/browser_run",
            Self::ProxyTerminalOutput(_) => "_ee/terminal_output",
            Self::ProxyTerminalCreate(_) => "_ee/terminal_create",
            Self::ProxyTerminalWait(_) => "_ee/terminal_wait",
            Self::ProxyTerminalKill(_) => "_ee/terminal_kill",
            Self::ProxyTerminalRelease(_) => "_ee/terminal_release",
            Self::ProxyTerminalOpen { .. } => "_ee/terminal_open",
            Self::ProxyTerminalList { .. } => "_ee/terminal_list",
            Self::ProxyTerminalInput { .. } => "_ee/terminal_input",
            Self::ProxyTerminalResize { .. } => "_ee/terminal_resize",
            Self::ProxyTerminalScreen { .. } => "_ee/terminal_screen",
            Self::ProxyTerminalWaitActivity { .. } => "_ee/terminal_wait_activity",
            Self::ProxyTerminalConnectionClosed { .. } => "_ee/terminal_connection_closed",
            Self::ReadTextFile(_) => FS_READ_TEXT_FILE_METHOD_NAME,
            Self::WriteTextFile(_) => FS_WRITE_TEXT_FILE_METHOD_NAME,
            Self::CreateTerminal(_) => TERMINAL_CREATE_METHOD_NAME,
            Self::TerminalOutput(_) => TERMINAL_OUTPUT_METHOD_NAME,
            Self::WaitForTerminalExit(_) => TERMINAL_WAIT_FOR_EXIT_METHOD_NAME,
            Self::KillTerminal(_) => TERMINAL_KILL_METHOD_NAME,
            Self::ReleaseTerminal(_) => TERMINAL_RELEASE_METHOD_NAME,
            Self::CreateElicitation(_) => ELICITATION_CREATE_METHOD_NAME,
        }
    }

    /// Bounded human target for a dispatched client request: file paths and
    /// search globs only. Queries, URLs, note keys, terminal identities, and free
    /// text never cross this boundary because they may carry secret values. Long
    /// paths collapse their middle directories (`src/…/asds/hello.txt`); reads
    /// with a line range append `(lines L-H)`.
    #[must_use]
    pub fn client_request_target(request: &ClientRequest) -> Option<String> {
        const MAX_TARGET_CHARS: usize = 160;
        let target = match request {
            ClientRequest::ReadTextFile(request) => {
                let mut target = Self::elide_middle_path(&request.path.display().to_string());
                if let (Some(line), Some(limit)) = (request.line, request.limit)
                    && line > 0
                    && limit > 0
                {
                    let last = line.saturating_add(limit - 1);
                    target.push_str(&format!(" (lines {line}-{last})"));
                }
                Some(target)
            }
            ClientRequest::WriteTextFile(request) => {
                Some(Self::elide_middle_path(&request.path.display().to_string()))
            }
            ClientRequest::ProxyListDirectory { path }
            | ClientRequest::ProxyListDirectoryAll { path } => Some(Self::elide_middle_path(path)),
            ClientRequest::ProxySearchFiles { pattern }
            | ClientRequest::ProxySearchFilesAll { pattern } => Some(pattern.clone()),
            ClientRequest::ProxySearchTextInFiles { file_glob, .. } => Some(file_glob.clone()),
            ClientRequest::ProxySearchTextRegex { file_glob: Some(glob), .. } => Some(glob.clone()),
            ClientRequest::ProxyReplaceText { path, .. }
            | ClientRequest::ProxyApplyPatch { path, .. }
            | ClientRequest::ProxyCreateTextFile { path, .. }
            | ClientRequest::ProxyOverwriteTextFile { path, .. }
            | ClientRequest::ProxyCreateDirectory { path }
            | ClientRequest::ProxyDeletePath { path }
            | ClientRequest::ProxyReadBuffer { path }
            | ClientRequest::ProxyReadBufferLines { path, .. }
            | ClientRequest::ProxyGetFileDiagnostics { path }
            | ClientRequest::ProxyDocumentSymbols { path }
            | ClientRequest::ProxyReferences { path, .. }
            | ClientRequest::ProxyListCodeActions { path, .. }
            | ClientRequest::ProxyApplyCodeAction { path, .. }
            | ClientRequest::ProxyFormatFile { path }
            | ClientRequest::ProxyPreviewRenameSymbol { path, .. }
            | ClientRequest::ProxyRenameSymbol { path, .. }
            | ClientRequest::ProxyGitDiffFile { path }
            | ClientRequest::ProxyFileDependencyMap { path }
            | ClientRequest::ProxySymbolDependencyMap { path, .. } => {
                Some(Self::elide_middle_path(path))
            }
            ClientRequest::ProxyCopyPath { source_path, destination_path }
            | ClientRequest::ProxyMovePath { source_path, destination_path } => Some(format!(
                "{} \u{2192} {}",
                Self::elide_middle_path(source_path),
                Self::elide_middle_path(destination_path)
            )),
            _ => None,
        };
        target.map(|value| {
            let mut chars = value.chars();
            let truncated: String = chars.by_ref().take(MAX_TARGET_CHARS).collect();
            if chars.next().is_some() { format!("{truncated}\u{2026}") } else { truncated }
        })
    }

    /// Collapses the middle of a path display when it is long or deep: keeps the
    /// first directory and the last two components joined by `…` (for example
    /// `src/weadasdqweqweqwe/asdasd/asds/hello.txt` becomes
    /// `src/…/asds/hello.txt`). Short and shallow paths stay untouched.
    #[must_use]
    fn elide_middle_path(path: &str) -> String {
        const MAX_DISPLAY_CHARS: usize = 40;
        const MAX_COMPONENTS: usize = 5;
        let is_absolute = path.starts_with('/');
        let components: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        const HEAD: usize = 1;
        const TAIL: usize = 2;
        let too_long = path.chars().count() > MAX_DISPLAY_CHARS;
        let too_deep = components.len() > MAX_COMPONENTS;
        if !too_long && !too_deep || components.len() <= HEAD + TAIL {
            return path.to_string();
        }
        let head = components[..HEAD].join("/");
        let tail = components[components.len() - TAIL..].join("/");
        let mut out = String::new();
        if is_absolute {
            out.push('/');
        }
        out.push_str(&head);
        out.push_str("/\u{2026}/");
        out.push_str(&tail);
        out
    }

    /// The session this request targets, when it is session-scoped.
    ///
    /// Elicitation requests may be request-scoped (outside any session).
    #[must_use]
    pub fn session_id(&self) -> Option<&ee_agent_protocol::SessionId> {
        match self {
            Self::ApproveWorkspaceMemoryMutation { .. }
            | Self::ProxyWorkspaceRoots
            | Self::ProxyListDirectory { .. }
            | Self::ProxyListDirectoryAll { .. }
            | Self::ProxySearchFiles { .. }
            | Self::ProxySearchFilesAll { .. }
            | Self::ProxySearchText { .. }
            | Self::ProxySearchTextRegex { .. }
            | Self::ProxySearchTextInFiles { .. }
            | Self::ProxyReplaceText { .. }
            | Self::ProxyApplyPatch { .. }
            | Self::ProxyCreateTextFile { .. }
            | Self::ProxyOverwriteTextFile { .. }
            | Self::ProxyCreateDirectory { .. }
            | Self::ProxyDeletePath { .. }
            | Self::ProxyCopyPath { .. }
            | Self::ProxyMovePath { .. }
            | Self::ProxyReadBuffer { .. }
            | Self::ProxyReadBufferLines { .. }
            | Self::ProxyOpenBuffers
            | Self::ProxyGetDiagnostics
            | Self::ProxyGetFileDiagnostics { .. }
            | Self::ProxyDocumentSymbols { .. }
            | Self::ProxyReferences { .. }
            | Self::ProxyListCodeActions { .. }
            | Self::ProxyApplyCodeAction { .. }
            | Self::ProxyFormatFile { .. }
            | Self::ProxyPreviewRenameSymbol { .. }
            | Self::ProxyRenameSymbol { .. }
            | Self::ProxyGitStatus
            | Self::ProxyGitLog { .. }
            | Self::ProxyGitDiff
            | Self::ProxyGitDiffStaged
            | Self::ProxyGitDiffFile { .. }
            | Self::ProxyChangedFiles
            | Self::ProxyReviewContext
            | Self::ProxyProjectInstructions
            | Self::ProxySaveNote { .. }
            | Self::ProxyReadNotes { .. }
            | Self::ProxyReadNote { .. }
            | Self::ProxyUpdateNote { .. }
            | Self::ProxyDeleteNote { .. }
            | Self::ProxyFileDependencyMap { .. }
            | Self::ProxySymbolDependencyMap { .. }
            | Self::ProxyWebSearch { .. }
            | Self::ProxyFetchUrl { .. }
            | Self::ProxyBrowserRun { .. } => None,
            Self::ProxyTerminalOutput(request) => Some(&request.session_id),
            Self::ProxyTerminalCreate(request) => Some(&request.session_id),
            Self::ProxyTerminalWait(request) => Some(&request.session_id),
            Self::ProxyTerminalKill(request) => Some(&request.session_id),
            Self::ProxyTerminalRelease(request) => Some(&request.session_id),
            Self::ProxyTerminalOpen { session_id, .. }
            | Self::ProxyTerminalList { session_id }
            | Self::ProxyTerminalInput { session_id, .. }
            | Self::ProxyTerminalResize { session_id, .. }
            | Self::ProxyTerminalScreen { session_id, .. }
            | Self::ProxyTerminalWaitActivity { session_id, .. }
            | Self::ProxyTerminalConnectionClosed { session_id } => Some(session_id),
            Self::ReadTextFile(request) => Some(&request.session_id),
            Self::WriteTextFile(request) => Some(&request.session_id),
            Self::CreateTerminal(request) => Some(&request.session_id),
            Self::TerminalOutput(request) => Some(&request.session_id),
            Self::WaitForTerminalExit(request) => Some(&request.session_id),
            Self::KillTerminal(request) => Some(&request.session_id),
            Self::ReleaseTerminal(request) => Some(&request.session_id),
            Self::CreateElicitation(request) => match &request.mode {
                ee_agent_protocol::ElicitationMode::Form(mode) => match &mode.scope {
                    ee_agent_protocol::ElicitationScope::Session(scope) => Some(&scope.session_id),
                    ee_agent_protocol::ElicitationScope::Request(_) => None,
                    _ => None,
                },
                ee_agent_protocol::ElicitationMode::Url(mode) => match &mode.scope {
                    ee_agent_protocol::ElicitationScope::Session(scope) => Some(&scope.session_id),
                    ee_agent_protocol::ElicitationScope::Request(_) => None,
                    _ => None,
                },
                // Non-exhaustive upstream; unknown modes carry no session.
                _ => None,
            },
        }
    }
}

/// The typed response for a handled [`ClientRequest`].
#[derive(Debug, Clone, PartialEq)]
pub enum ClientRequestResponse {
    /// Typed answer for one workspace-memory mutation approval request.
    WorkspaceMemoryApproval {
        approved: bool,
    },
    ProxyValue(serde_json::Value),
    ReadTextFile(ReadTextFileResponse),
    WriteTextFile(WriteTextFileResponse),
    CreateTerminal(CreateTerminalResponse),
    TerminalOutput(TerminalOutputResponse),
    WaitForTerminalExit(WaitForTerminalExitResponse),
    KillTerminal(KillTerminalResponse),
    ReleaseTerminal(ReleaseTerminalResponse),
    CreateElicitation(CreateElicitationResponse),
}

impl ClientRequestResponse {
    /// Serializes the response payload into its wire shape (without the
    /// enum tag).
    pub fn into_value(self) -> Result<serde_json::Value, serde_json::Error> {
        match self {
            Self::WorkspaceMemoryApproval { approved } => {
                serde_json::to_value(serde_json::json!({ "approved": approved }))
            }
            Self::ProxyValue(response) => Ok(response),
            Self::ReadTextFile(response) => serde_json::to_value(response),
            Self::WriteTextFile(response) => serde_json::to_value(response),
            Self::CreateTerminal(response) => serde_json::to_value(response),
            Self::TerminalOutput(response) => serde_json::to_value(response),
            Self::WaitForTerminalExit(response) => serde_json::to_value(response),
            Self::KillTerminal(response) => serde_json::to_value(response),
            Self::ReleaseTerminal(response) => serde_json::to_value(response),
            Self::CreateElicitation(response) => serde_json::to_value(response),
        }
    }
}

/// Result of handling one inbound request.
pub type ClientRequestResult = std::result::Result<ClientRequestResponse, AgentError>;

/// Handles agent-to-client file, terminal, and elicitation requests.
///
/// Implementations are provided by the editor integration (Phase 4 bridges)
/// and must enforce approvals through the permission broker before any file
/// write or terminal execution.
///
/// Implementers return a boxed future (the `async_trait` pattern): the host
/// stores the handler behind `Arc<dyn ClientRequestHandler>`, which rules
/// out async-fn-in-trait syntax.
pub trait ClientRequestHandler: Send + Sync + 'static {
    /// The capabilities this handler implements; advertised during
    /// `initialize`.
    fn capabilities(&self) -> HandlerCapabilities;

    /// Handles one inbound request.
    ///
    /// Must return the response matching the request variant; returning a
    /// different variant is a host-side programming error and becomes an
    /// internal error response.  Handlers may be slow (I/O, approvals) but
    /// should spawn long work rather than blocking the connection task.
    fn handle(
        &self,
        request: ClientRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ClientRequestResult> + Send + '_>>;
}

/// Default handler: advertises nothing and denies everything.
///
/// Used when the host is built without a bridge (fail closed).
#[derive(Debug, Clone, Copy, Default)]
pub struct DenyAllHandler;

impl ClientRequestHandler for DenyAllHandler {
    fn capabilities(&self) -> HandlerCapabilities {
        HandlerCapabilities::none()
    }

    fn handle(
        &self,
        request: ClientRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ClientRequestResult> + Send + '_>> {
        Box::pin(async move {
            Err(AgentError::CapabilityUnsupported { method: request.method().to_string() })
        })
    }
}

/// Records inbound requests for tests and audits without executing them.
#[derive(Debug, Clone, Default)]
pub struct RecordingHandler {
    pub capabilities: HandlerCapabilities,
    pub seen: std::sync::Arc<std::sync::Mutex<Vec<ClientRequest>>>,
}

impl RecordingHandler {
    /// Creates a handler that records every request.
    #[must_use]
    pub fn new(capabilities: HandlerCapabilities) -> Self {
        Self { capabilities, seen: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())) }
    }

    /// The requests received so far, in order.
    #[must_use]
    pub fn seen(&self) -> Vec<ClientRequest> {
        self.seen.lock().expect("recording handler poisoned").clone()
    }
}

impl ClientRequestHandler for RecordingHandler {
    fn capabilities(&self) -> HandlerCapabilities {
        self.capabilities
    }

    fn handle(
        &self,
        request: ClientRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ClientRequestResult> + Send + '_>> {
        Box::pin(async move {
            self.seen.lock().expect("recording handler poisoned").push(request.clone());
            Err(AgentError::PermissionDenied { reason: "recording handler denies".into() })
        })
    }
}

#[cfg(test)]
mod tests;
