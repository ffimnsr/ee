//! Socket proxy backend implementing `EeProxyBackend`.
use std::collections::HashMap;

use async_trait::async_trait;
use std::io::{BufReader, BufWriter, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use super::proxy_calls::ProxyCall;
use super::*;

mod wire;

use wire::{proxy_tool_value, proxy_value, reader_loop};

pub(super) struct SocketProxyBackend {
    pub(super) inner: Arc<SocketProxyState>,
}

/// Shared connection state: one writer lock plus a pending-reply table keyed
/// by request id. Responses may arrive out of order because the editor
/// pipelines proxy calls.
pub(super) struct SocketProxyState {
    pub(super) writer: Mutex<BufWriter<UnixStream>>,
    pub(super) pending:
        Mutex<HashMap<u64, mpsc::Sender<Result<serde_json::Value, ee_mcp::ProxyToolError>>>>,
    pub(super) next_id: AtomicU64,
}

/// Read budget for one synchronous proxy reply. Covers the longest bounded
/// `ee_terminal_wait_activity` wait (`MAX_TERMINAL_WAIT_ACTIVITY_MS`) plus slack.
const PROXY_SOCKET_READ_TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(ee_mcp::MAX_TERMINAL_WAIT_ACTIVITY_MS + 15_000);

impl SocketProxyBackend {
    pub(super) fn connect(socket: &PathBuf, token: &str) -> std::io::Result<Self> {
        let stream = UnixStream::connect(socket)?;
        Self::from_stream(stream, token)
    }

    pub(super) fn from_stream(stream: UnixStream, token: &str) -> std::io::Result<Self> {
        let mut writer = BufWriter::new(stream.try_clone()?);
        writeln!(writer, "{token}")?;
        writer.flush()?;
        let state = Arc::new(SocketProxyState {
            writer: Mutex::new(writer),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        });
        let reader_state = Arc::clone(&state);
        std::thread::Builder::new()
            .name(String::from("ee-proxy-socket-reader"))
            .spawn(move || reader_loop(BufReader::new(stream), reader_state))?;
        Ok(Self { inner: state })
    }

    fn call_tool_value(
        &self,
        call: ProxyCall,
    ) -> Result<serde_json::Value, ee_mcp::ProxyToolError> {
        let proxy_error =
            |message: String| ee_mcp::ProxyToolError { message, is_permission_denied: false };
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let frame = serde_json::json!({ "id": id, "params": call });
        let (tx, rx) = mpsc::channel();
        self.inner.pending.lock().expect("proxy pending poisoned").insert(id, tx);
        {
            let mut writer = self.inner.writer.lock().expect("proxy writer poisoned");
            let write = writeln!(writer, "{frame}").and_then(|()| writer.flush());
            if let Err(write_error) = write {
                drop(writer);
                self.inner.pending.lock().expect("proxy pending poisoned").remove(&id);
                return Err(proxy_error(write_error.to_string()));
            }
        }
        match rx.recv_timeout(PROXY_SOCKET_READ_TIMEOUT) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.inner.pending.lock().expect("proxy pending poisoned").remove(&id);
                Err(proxy_error(format!(
                    "proxy reply timed out after {PROXY_SOCKET_READ_TIMEOUT:?}"
                )))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.inner.pending.lock().expect("proxy pending poisoned").remove(&id);
                Err(proxy_error(String::from("proxy connection closed")))
            }
        }
    }

    pub(super) fn call_value(&self, call: ProxyCall) -> Result<serde_json::Value, String> {
        self.call_tool_value(call).map_err(|error| error.message)
    }

    fn call_tool_text(&self, call: ProxyCall) -> Result<String, ee_mcp::ProxyToolError> {
        self.call_tool_value(call)?.as_str().map(ToOwned::to_owned).ok_or_else(|| {
            ee_mcp::ProxyToolError {
                message: String::from("proxy reply missing string value"),
                is_permission_denied: false,
            }
        })
    }

    pub(super) fn call_text(&self, call: ProxyCall) -> Result<String, String> {
        self.call_value(call)?
            .as_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| String::from("proxy reply missing string value"))
    }

    pub(super) fn filesystem_call(
        &self,
        call: ProxyCall,
        tool: &str,
    ) -> Result<ee_mcp::FilesystemResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(call).map_err(|message| ee_mcp::ProxyToolError {
                message,
                is_permission_denied: false,
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy {tool} reply invalid: {error}"),
            is_permission_denied: false,
        })
    }
}

#[async_trait]
impl ee_mcp::EeProxyBackend for SocketProxyBackend {
    async fn remember_workspace_fact(
        &self,
        key: String,
        value: String,
    ) -> Result<ee_mcp::WorkspaceFactMutationResult, ee_mcp::ProxyToolError> {
        proxy_value(
            &self.call_value(ProxyCall::RememberWorkspaceFact { key, value }),
            "remember_workspace_fact",
        )
    }

    async fn replace_workspace_fact(
        &self,
        key: String,
        value: String,
    ) -> Result<ee_mcp::WorkspaceFactMutationResult, ee_mcp::ProxyToolError> {
        proxy_value(
            &self.call_value(ProxyCall::ReplaceWorkspaceFact { key, value }),
            "replace_workspace_fact",
        )
    }

    async fn recall_workspace_facts(
        &self,
        query: String,
    ) -> Result<ee_mcp::WorkspaceFactsResult, ee_mcp::ProxyToolError> {
        proxy_value(
            &self.call_value(ProxyCall::RecallWorkspaceFacts { query }),
            "recall_workspace_facts",
        )
    }

    async fn read_workspace_fact(
        &self,
        key: String,
    ) -> Result<ee_mcp::WorkspaceFact, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::ReadWorkspaceFact { key }), "read_workspace_fact")
    }

    async fn forget_workspace_fact(
        &self,
        key: String,
    ) -> Result<ee_mcp::WorkspaceFactMutationResult, ee_mcp::ProxyToolError> {
        proxy_value(
            &self.call_value(ProxyCall::ForgetWorkspaceFact { key }),
            "forget_workspace_fact",
        )
    }

    async fn list_workspace_facts(
        &self,
        limit: u32,
    ) -> Result<ee_mcp::WorkspaceFactsResult, ee_mcp::ProxyToolError> {
        proxy_value(
            &self.call_value(ProxyCall::ListWorkspaceFacts { limit }),
            "list_workspace_facts",
        )
    }

    async fn retract_workspace_fact(
        &self,
        key: String,
    ) -> Result<ee_mcp::WorkspaceFactMutationResult, ee_mcp::ProxyToolError> {
        proxy_value(
            &self.call_value(ProxyCall::RetractWorkspaceFact { key }),
            "retract_workspace_fact",
        )
    }

    async fn export_workspace_memory(
        &self,
        include_values: bool,
    ) -> Result<serde_json::Value, ee_mcp::ProxyToolError> {
        proxy_value(
            &self.call_value(ProxyCall::ExportWorkspaceMemory { include_values }),
            "export_workspace_memory",
        )
    }

    async fn import_workspace_memory(
        &self,
        export_json: String,
    ) -> Result<serde_json::Value, ee_mcp::ProxyToolError> {
        proxy_value(
            &self.call_value(ProxyCall::ImportWorkspaceMemory { export_json }),
            "import_workspace_memory",
        )
    }

    async fn clear_workspace_memory(&self) -> Result<serde_json::Value, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::ClearWorkspaceMemory), "clear_workspace_memory")
    }

    async fn web_search(
        &self,
        request: ee_mcp::WebSearchRequest,
    ) -> Result<ee_mcp::WebSearchResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::WebSearch { query: request.query }), "web_search")
    }

    async fn fetch_url(
        &self,
        request: ee_mcp::FetchUrlRequest,
    ) -> Result<ee_mcp::FetchUrlResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::FetchUrl { url: request.url }), "fetch_url")
    }

    async fn browser_run(
        &self,
        request: ee_mcp::BrowserRunRequest,
    ) -> Result<ee_mcp::BrowserRunResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::BrowserRun { request }), "browser_run")
    }

    async fn workspace_roots(
        &self,
    ) -> Result<ee_mcp::WorkspaceRootsResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::WorkspaceRoots).map_err(|message| {
                ee_mcp::ProxyToolError { message, is_permission_denied: false }
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy workspace_roots reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn list_directory(
        &self,
        path: String,
    ) -> Result<ee_mcp::ListDirectoryResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::ListDirectory { path }).map_err(|message| {
                ee_mcp::ProxyToolError { message, is_permission_denied: false }
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy list_directory reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn list_directory_all(
        &self,
        path: String,
    ) -> Result<ee_mcp::ListDirectoryAllResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::ListDirectoryAll { path }).map_err(|message| {
                ee_mcp::ProxyToolError { message, is_permission_denied: false }
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy list_directory_all reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn search_files(
        &self,
        pattern: String,
    ) -> Result<ee_mcp::SearchFilesResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::SearchFiles { pattern }).map_err(|message| {
                ee_mcp::ProxyToolError { message, is_permission_denied: false }
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy search_files reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn search_files_all(
        &self,
        pattern: String,
    ) -> Result<ee_mcp::SearchFilesAllResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::SearchFilesAll { pattern }).map_err(|message| {
                ee_mcp::ProxyToolError { message, is_permission_denied: false }
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy search_files_all reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn search_text(
        &self,
        query: String,
    ) -> Result<ee_mcp::SearchTextResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::SearchText { query }).map_err(|message| {
                ee_mcp::ProxyToolError { message, is_permission_denied: false }
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy search_text reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn search_text_regex(
        &self,
        pattern: String,
        file_glob: Option<String>,
    ) -> Result<ee_mcp::SearchTextResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::SearchTextRegex { pattern, file_glob }).map_err(
                |message| ee_mcp::ProxyToolError { message, is_permission_denied: false },
            )?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy search_text_regex reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn search_text_in_files(
        &self,
        query: String,
        file_glob: String,
    ) -> Result<ee_mcp::SearchTextResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::SearchTextInFiles { query, file_glob }).map_err(
                |message| ee_mcp::ProxyToolError { message, is_permission_denied: false },
            )?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy search_text_in_files reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn replace_text(
        &self,
        path: String,
        old_text: String,
        new_text: String,
    ) -> Result<ee_mcp::EditTextResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::ReplaceText { path, old_text, new_text }).map_err(
                |message| ee_mcp::ProxyToolError { message, is_permission_denied: false },
            )?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy replace_text reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn apply_patch(
        &self,
        path: String,
        edits: Vec<ee_mcp::TextEdit>,
    ) -> Result<ee_mcp::EditTextResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::ApplyPatch { path, edits }).map_err(|message| {
                ee_mcp::ProxyToolError { message, is_permission_denied: false }
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy apply_patch reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn create_text_file(
        &self,
        path: String,
        content: String,
    ) -> Result<ee_mcp::EditTextResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::CreateTextFile { path, content }).map_err(|message| {
                ee_mcp::ProxyToolError { message, is_permission_denied: false }
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy create_text_file reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn overwrite_text_file(
        &self,
        path: String,
        content: String,
    ) -> Result<ee_mcp::EditTextResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::OverwriteTextFile { path, content }).map_err(|message| {
                ee_mcp::ProxyToolError { message, is_permission_denied: false }
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy overwrite_text_file reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn create_directory(
        &self,
        path: String,
    ) -> Result<ee_mcp::FilesystemResult, ee_mcp::ProxyToolError> {
        self.filesystem_call(ProxyCall::CreateDirectory { path }, "create_directory")
    }

    async fn delete_path(
        &self,
        path: String,
    ) -> Result<ee_mcp::FilesystemResult, ee_mcp::ProxyToolError> {
        self.filesystem_call(ProxyCall::DeletePath { path }, "delete_path")
    }

    async fn copy_path(
        &self,
        source_path: String,
        destination_path: String,
    ) -> Result<ee_mcp::FilesystemResult, ee_mcp::ProxyToolError> {
        self.filesystem_call(ProxyCall::CopyPath { source_path, destination_path }, "copy_path")
    }

    async fn move_path(
        &self,
        source_path: String,
        destination_path: String,
    ) -> Result<ee_mcp::FilesystemResult, ee_mcp::ProxyToolError> {
        self.filesystem_call(ProxyCall::MovePath { source_path, destination_path }, "move_path")
    }

    async fn read_buffer(&self, path: String) -> Result<String, ee_mcp::ProxyToolError> {
        self.call_text(ProxyCall::ReadBuffer { path })
            .map_err(|message| ee_mcp::ProxyToolError { message, is_permission_denied: false })
    }

    async fn read_buffer_lines(
        &self,
        path: String,
        line: u32,
        limit: u32,
    ) -> Result<String, ee_mcp::ProxyToolError> {
        self.call_text(ProxyCall::ReadBufferLines { path, line, limit })
            .map_err(|message| ee_mcp::ProxyToolError { message, is_permission_denied: false })
    }

    async fn open_buffers(&self) -> Result<ee_mcp::OpenBuffersResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::OpenBuffers).map_err(|message| ee_mcp::ProxyToolError {
                message,
                is_permission_denied: false,
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy open_buffers reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn get_diagnostics(&self) -> Result<ee_mcp::DiagnosticsResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::GetDiagnostics).map_err(|message| {
                ee_mcp::ProxyToolError { message, is_permission_denied: false }
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy get_diagnostics reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn get_file_diagnostics(
        &self,
        path: String,
    ) -> Result<ee_mcp::DiagnosticsResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::GetFileDiagnostics { path }).map_err(|message| {
                ee_mcp::ProxyToolError { message, is_permission_denied: false }
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy get_file_diagnostics reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn document_symbols(
        &self,
        path: String,
    ) -> Result<ee_mcp::DocumentSymbolsResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::DocumentSymbols { path }).map_err(|message| {
                ee_mcp::ProxyToolError { message, is_permission_denied: false }
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy document_symbols reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn references(
        &self,
        path: String,
        line: u32,
        character: u32,
    ) -> Result<ee_mcp::ReferencesResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::References { path, line, character }).map_err(
                |message| ee_mcp::ProxyToolError { message, is_permission_denied: false },
            )?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy references reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn list_code_actions(
        &self,
        path: String,
        line: u32,
        character: u32,
    ) -> Result<ee_mcp::CodeActionsResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::ListCodeActions { path, line, character }).map_err(
                |message| ee_mcp::ProxyToolError { message, is_permission_denied: false },
            )?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy list_code_actions reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn apply_code_action(
        &self,
        path: String,
        action_id: String,
    ) -> Result<ee_mcp::EditTextResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::ApplyCodeAction { path, action_id }).map_err(|message| {
                ee_mcp::ProxyToolError { message, is_permission_denied: false }
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy apply_code_action reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn format_file(
        &self,
        path: String,
    ) -> Result<ee_mcp::EditTextResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::FormatFile { path }).map_err(|message| {
                ee_mcp::ProxyToolError { message, is_permission_denied: false }
            })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy format_file reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn preview_rename_symbol(
        &self,
        path: String,
        line: u32,
        character: u32,
        new_name: String,
    ) -> Result<ee_mcp::RenamePreviewResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::PreviewRenameSymbol { path, line, character, new_name })
                .map_err(|message| ee_mcp::ProxyToolError {
                    message,
                    is_permission_denied: false,
                })?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy preview_rename_symbol reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn rename_symbol(
        &self,
        path: String,
        line: u32,
        character: u32,
        new_name: String,
    ) -> Result<ee_mcp::WorkspaceEditResult, ee_mcp::ProxyToolError> {
        serde_json::from_value(
            self.call_value(ProxyCall::RenameSymbol { path, line, character, new_name }).map_err(
                |message| ee_mcp::ProxyToolError { message, is_permission_denied: false },
            )?,
        )
        .map_err(|error| ee_mcp::ProxyToolError {
            message: format!("proxy rename_symbol reply invalid: {error}"),
            is_permission_denied: false,
        })
    }

    async fn git_status(&self) -> Result<ee_mcp::GitStatusResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::GitStatus), "git_status")
    }

    async fn git_log(
        &self,
        limit: Option<u32>,
    ) -> Result<ee_mcp::GitLogResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::GitLog { limit }), "git_log")
    }

    async fn git_diff(&self) -> Result<ee_mcp::GitDiffResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::GitDiff), "git_diff")
    }

    async fn git_diff_staged(&self) -> Result<ee_mcp::GitDiffResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::GitDiffStaged), "git_diff_staged")
    }

    async fn git_diff_file(
        &self,
        path: String,
    ) -> Result<ee_mcp::GitDiffResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::GitDiffFile { path }), "git_diff_file")
    }

    async fn changed_files(&self) -> Result<ee_mcp::ChangedFilesResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::ChangedFiles), "changed_files")
    }

    async fn review_context(&self) -> Result<ee_mcp::ReviewContextResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::ReviewContext), "review_context")
    }

    async fn project_instructions(
        &self,
    ) -> Result<ee_mcp::ProjectInstructionsResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::ProjectInstructions), "project_instructions")
    }

    async fn save_note(
        &self,
        key: String,
        content: String,
    ) -> Result<ee_mcp::SessionNoteResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::SaveNote { key, content }), "save_note")
    }

    async fn read_notes(&self) -> Result<ee_mcp::SessionNotesResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::ReadNotes), "read_notes")
    }

    async fn read_note(
        &self,
        key: String,
    ) -> Result<ee_mcp::SessionNoteResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::ReadNote { key }), "read_note")
    }

    async fn update_note(
        &self,
        key: String,
        content: String,
    ) -> Result<ee_mcp::SessionNoteResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::UpdateNote { key, content }), "update_note")
    }

    async fn delete_note(
        &self,
        key: String,
    ) -> Result<ee_mcp::SessionNoteDeletion, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::DeleteNote { key }), "delete_note")
    }

    async fn file_dependency_map(
        &self,
        path: String,
    ) -> Result<ee_mcp::FileDependencyMapResult, ee_mcp::ProxyToolError> {
        proxy_value(&self.call_value(ProxyCall::FileDependencyMap { path }), "file_dependency_map")
    }

    async fn symbol_dependency_map(
        &self,
        path: String,
        line: u32,
        character: u32,
    ) -> Result<ee_mcp::SymbolDependencyMapResult, ee_mcp::ProxyToolError> {
        proxy_value(
            &self.call_value(ProxyCall::SymbolDependencyMap { path, line, character }),
            "symbol_dependency_map",
        )
    }

    async fn read_text_file(
        &self,
        path: String,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String, ee_mcp::ProxyToolError> {
        let call = ProxyCall::ReadTextFile { path, line, limit };
        self.call_text(call)
            .map_err(|message| ee_mcp::ProxyToolError { message, is_permission_denied: false })
    }

    async fn write_text_file(
        &self,
        path: String,
        content: String,
    ) -> Result<(), ee_mcp::ProxyToolError> {
        let call = ProxyCall::WriteTextFile { path, content };
        let _ = self
            .call_text(call)
            .map_err(|message| ee_mcp::ProxyToolError { message, is_permission_denied: false })?;
        Ok(())
    }

    async fn terminal_create(
        &self,
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
        env: Vec<(String, String)>,
    ) -> Result<String, ee_mcp::ProxyToolError> {
        let call = ProxyCall::TerminalCreate { command, args, cwd, env };
        self.call_text(call)
            .map_err(|message| ee_mcp::ProxyToolError { message, is_permission_denied: false })
    }

    async fn terminal_output(
        &self,
        terminal_id: String,
    ) -> Result<ee_mcp::TerminalOutputResult, ee_mcp::ProxyToolError> {
        proxy_value(
            &self.call_value(ProxyCall::TerminalOutput { terminal_id, since: None }),
            "terminal_output",
        )
    }

    async fn terminal_output_since(
        &self,
        terminal_id: String,
        since_seq: u64,
    ) -> Result<ee_mcp::TerminalOutputResult, ee_mcp::ProxyToolError> {
        proxy_value(
            &self.call_value(ProxyCall::TerminalOutput { terminal_id, since: Some(since_seq) }),
            "terminal_output_since",
        )
    }

    async fn terminal_wait(
        &self,
        terminal_id: String,
    ) -> Result<ee_mcp::TerminalWaitResult, ee_mcp::ProxyToolError> {
        proxy_value(
            &self.call_value(ProxyCall::TerminalWait { terminal_id, timeout_ms: None }),
            "terminal_wait",
        )
    }

    async fn terminal_wait_long(
        &self,
        terminal_id: String,
        timeout_ms: u64,
    ) -> Result<ee_mcp::TerminalWaitResult, ee_mcp::ProxyToolError> {
        proxy_value(
            &self.call_value(ProxyCall::TerminalWait { terminal_id, timeout_ms: Some(timeout_ms) }),
            "terminal_wait_long",
        )
    }

    async fn terminal_kill(&self, terminal_id: String) -> Result<(), ee_mcp::ProxyToolError> {
        self.call_text(ProxyCall::TerminalKill { terminal_id })
            .map(|_| ())
            .map_err(|message| ee_mcp::ProxyToolError { message, is_permission_denied: false })
    }

    async fn terminal_release(&self, terminal_id: String) -> Result<(), ee_mcp::ProxyToolError> {
        self.call_text(ProxyCall::TerminalRelease { terminal_id })
            .map(|_| ())
            .map_err(|message| ee_mcp::ProxyToolError { message, is_permission_denied: false })
    }

    async fn terminal_open(
        &self,
        request: ee_mcp::TerminalOpenParams,
    ) -> Result<String, ee_mcp::ProxyToolError> {
        let call = ProxyCall::TerminalOpen {
            command: request.command,
            args: request.args,
            cwd: request.cwd,
            env: request.env,
            cols: request.cols,
            rows: request.rows,
            name: request.name,
        };
        self.call_tool_text(call)
    }

    async fn terminal_list(&self) -> Result<ee_mcp::TerminalListResult, ee_mcp::ProxyToolError> {
        proxy_tool_value(self.call_tool_value(ProxyCall::TerminalList), "terminal_list")
    }

    async fn terminal_input(
        &self,
        terminal_id: String,
        input: String,
    ) -> Result<ee_mcp::TerminalInputResult, ee_mcp::ProxyToolError> {
        proxy_tool_value(
            self.call_tool_value(ProxyCall::TerminalInput { terminal_id, input }),
            "terminal_input",
        )
    }

    async fn terminal_resize(
        &self,
        terminal_id: String,
        cols: u16,
        rows: u16,
    ) -> Result<ee_mcp::TerminalResizeResult, ee_mcp::ProxyToolError> {
        proxy_tool_value(
            self.call_tool_value(ProxyCall::TerminalResize { terminal_id, cols, rows }),
            "terminal_resize",
        )
    }

    async fn terminal_screen(
        &self,
        terminal_id: String,
    ) -> Result<ee_mcp::TerminalScreenResult, ee_mcp::ProxyToolError> {
        proxy_tool_value(
            self.call_tool_value(ProxyCall::TerminalScreen { terminal_id }),
            "terminal_screen",
        )
    }

    async fn terminal_wait_activity(
        &self,
        terminal_id: String,
        timeout_ms: u64,
        after_seq: Option<u64>,
        after_revision: Option<u64>,
    ) -> Result<ee_mcp::TerminalWaitActivityResult, ee_mcp::ProxyToolError> {
        proxy_tool_value(
            self.call_tool_value(ProxyCall::TerminalWaitActivity {
                terminal_id,
                timeout_ms,
                after_seq,
                after_revision,
            }),
            "terminal_wait_activity",
        )
    }

    async fn turn_evidence_summary(
        &self,
        session_id: Option<String>,
        turn_id: Option<u64>,
    ) -> Result<serde_json::Value, ee_mcp::ProxyToolError> {
        self.call_value(ProxyCall::TurnEvidenceSummary { session_id, turn_id })
            .map_err(|message| ee_mcp::ProxyToolError { message, is_permission_denied: false })
    }

    async fn verify_workspace_fact(
        &self,
        session_id: String,
        turn_id: u64,
        key: String,
    ) -> Result<ee_mcp::WorkspaceFactMutationResult, ee_mcp::ProxyToolError> {
        proxy_value(
            &self.call_value(ProxyCall::VerifyWorkspaceFact { session_id, turn_id, key }),
            "verify_workspace_fact",
        )
    }

    fn supported_tools(&self) -> Option<Vec<String>> {
        Some(ee_mcp::STABLE_TOOL_NAMES.iter().map(|tool| (*tool).to_string()).collect())
    }

    fn diagnostics(&self) -> Vec<String> {
        self.call_text(ProxyCall::Diagnostics)
            .map(|text| text.lines().map(ToOwned::to_owned).collect())
            .unwrap_or_default()
    }
}
