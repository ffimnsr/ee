//! EeProxyBackend for the host proxy backend: the full trait surface.
use async_trait::async_trait;

use super::*;

#[async_trait]
impl EeProxyBackend for HostProxyBackend {
    fn requires_blocking_dispatch(&self) -> bool {
        false
    }

    fn supported_tools(&self) -> Option<Vec<String>> {
        self.supported_tools.clone()
    }

    fn exposes_turn_evidence_summary(&self) -> bool {
        self.threads
            .lock()
            .expect("threads poisoned")
            .values()
            .any(|thread| thread.agent_id == self.agent_id && thread.has_turn_evidence())
    }

    async fn web_search(
        &self,
        request: WebSearchRequest,
    ) -> Result<WebSearchResult, ProxyToolError> {
        proxy_value(
            self.call(ClientRequest::ProxyWebSearch {
                query: request.query,
                scope: self.scope.clone(),
            })
            .await?,
            "web_search",
        )
    }

    async fn fetch_url(&self, request: FetchUrlRequest) -> Result<FetchUrlResult, ProxyToolError> {
        proxy_value(
            self.call(ClientRequest::ProxyFetchUrl { url: request.url, scope: self.scope.clone() })
                .await?,
            "fetch_url",
        )
    }

    async fn browser_run(
        &self,
        request: BrowserRunRequest,
    ) -> Result<BrowserRunResult, ProxyToolError> {
        proxy_value(
            self.call(ClientRequest::ProxyBrowserRun { request, scope: self.scope.clone() })
                .await?,
            "browser_run",
        )
    }

    async fn workspace_roots(&self) -> Result<WorkspaceRootsResult, ProxyToolError> {
        match self.call(ClientRequest::ProxyWorkspaceRoots).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy workspace_roots returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy workspace_roots returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn list_directory(&self, path: String) -> Result<ListDirectoryResult, ProxyToolError> {
        match self.call(ClientRequest::ProxyListDirectory { path }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy list_directory returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy list_directory returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn list_directory_all(
        &self,
        path: String,
    ) -> Result<ListDirectoryAllResult, ProxyToolError> {
        match self.call(ClientRequest::ProxyListDirectoryAll { path }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy list_directory returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy list_directory returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn search_files(&self, pattern: String) -> Result<SearchFilesResult, ProxyToolError> {
        match self.call(ClientRequest::ProxySearchFiles { pattern }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy search_files returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy search_files returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn search_files_all(
        &self,
        pattern: String,
    ) -> Result<SearchFilesAllResult, ProxyToolError> {
        match self.call(ClientRequest::ProxySearchFilesAll { pattern }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy search_files returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy search_files returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn search_text(&self, query: String) -> Result<SearchTextResult, ProxyToolError> {
        match self.call(ClientRequest::ProxySearchText { query }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy search_text returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy search_text returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn search_text_regex(
        &self,
        pattern: String,
        file_glob: Option<String>,
    ) -> Result<SearchTextResult, ProxyToolError> {
        match self.call(ClientRequest::ProxySearchTextRegex { pattern, file_glob }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy search_text returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy search_text returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn search_text_in_files(
        &self,
        query: String,
        file_glob: String,
    ) -> Result<SearchTextResult, ProxyToolError> {
        match self.call(ClientRequest::ProxySearchTextInFiles { query, file_glob }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!(
                        "proxy search_text_in_files returned invalid payload: {error}"
                    ),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy search_text_in_files returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn replace_text(
        &self,
        path: String,
        old_text: String,
        new_text: String,
    ) -> Result<EditTextResult, ProxyToolError> {
        match self.call(ClientRequest::ProxyReplaceText { path, old_text, new_text }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy replace_text returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy replace_text returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn apply_patch(
        &self,
        path: String,
        edits: Vec<TextEdit>,
    ) -> Result<EditTextResult, ProxyToolError> {
        let edits = edits
            .into_iter()
            .map(|edit| ProxyTextEdit { old_text: edit.old_text, new_text: edit.new_text })
            .collect();
        match self.call(ClientRequest::ProxyApplyPatch { path, edits }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy apply_patch returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy apply_patch returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn create_text_file(
        &self,
        path: String,
        content: String,
    ) -> Result<EditTextResult, ProxyToolError> {
        match self.call(ClientRequest::ProxyCreateTextFile { path, content }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy create_text_file returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy create_text_file returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn overwrite_text_file(
        &self,
        path: String,
        content: String,
    ) -> Result<EditTextResult, ProxyToolError> {
        match self.call(ClientRequest::ProxyOverwriteTextFile { path, content }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy overwrite_text_file returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy overwrite_text_file returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn create_directory(&self, path: String) -> Result<FilesystemResult, ProxyToolError> {
        proxy_value(
            self.call(ClientRequest::ProxyCreateDirectory { path }).await?,
            "create_directory",
        )
    }

    async fn delete_path(&self, path: String) -> Result<FilesystemResult, ProxyToolError> {
        proxy_value(self.call(ClientRequest::ProxyDeletePath { path }).await?, "delete_path")
    }

    async fn copy_path(
        &self,
        source_path: String,
        destination_path: String,
    ) -> Result<FilesystemResult, ProxyToolError> {
        proxy_value(
            self.call(ClientRequest::ProxyCopyPath { source_path, destination_path }).await?,
            "copy_path",
        )
    }

    async fn move_path(
        &self,
        source_path: String,
        destination_path: String,
    ) -> Result<FilesystemResult, ProxyToolError> {
        proxy_value(
            self.call(ClientRequest::ProxyMovePath { source_path, destination_path }).await?,
            "move_path",
        )
    }

    async fn read_buffer(&self, path: String) -> Result<String, ProxyToolError> {
        match self.call(ClientRequest::ProxyReadBuffer { path }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                value.as_str().map(ToOwned::to_owned).ok_or_else(|| ProxyToolError {
                    message: String::from("proxy read_buffer returned invalid payload"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy read_buffer returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn read_buffer_lines(
        &self,
        path: String,
        line: u32,
        limit: u32,
    ) -> Result<String, ProxyToolError> {
        match self.call(ClientRequest::ProxyReadBufferLines { path, line, limit }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                value.as_str().map(ToOwned::to_owned).ok_or_else(|| ProxyToolError {
                    message: String::from("proxy read_buffer_lines returned invalid payload"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy read_buffer_lines returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn open_buffers(&self) -> Result<OpenBuffersResult, ProxyToolError> {
        match self.call(ClientRequest::ProxyOpenBuffers).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy open_buffers returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy open_buffers returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn get_diagnostics(&self) -> Result<DiagnosticsResult, ProxyToolError> {
        match self.call(ClientRequest::ProxyGetDiagnostics).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy get_diagnostics returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy get_diagnostics returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn get_file_diagnostics(
        &self,
        path: String,
    ) -> Result<DiagnosticsResult, ProxyToolError> {
        match self.call(ClientRequest::ProxyGetFileDiagnostics { path }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!(
                        "proxy get_file_diagnostics returned invalid payload: {error}"
                    ),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy get_file_diagnostics returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn document_symbols(
        &self,
        path: String,
    ) -> Result<DocumentSymbolsResult, ProxyToolError> {
        match self.call(ClientRequest::ProxyDocumentSymbols { path }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy document_symbols returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy document_symbols returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn references(
        &self,
        path: String,
        line: u32,
        character: u32,
    ) -> Result<ReferencesResult, ProxyToolError> {
        match self.call(ClientRequest::ProxyReferences { path, line, character }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy references returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy references returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn list_code_actions(
        &self,
        path: String,
        line: u32,
        character: u32,
    ) -> Result<CodeActionsResult, ProxyToolError> {
        match self.call(ClientRequest::ProxyListCodeActions { path, line, character }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy list_code_actions returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy list_code_actions returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn apply_code_action(
        &self,
        path: String,
        action_id: String,
    ) -> Result<EditTextResult, ProxyToolError> {
        match self.call(ClientRequest::ProxyApplyCodeAction { path, action_id }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy apply_code_action returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy apply_code_action returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn format_file(&self, path: String) -> Result<EditTextResult, ProxyToolError> {
        match self.call(ClientRequest::ProxyFormatFile { path }).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy format_file returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy format_file returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn preview_rename_symbol(
        &self,
        path: String,
        line: u32,
        character: u32,
        new_name: String,
    ) -> Result<RenamePreviewResult, ProxyToolError> {
        match self
            .call(ClientRequest::ProxyPreviewRenameSymbol { path, line, character, new_name })
            .await?
        {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!(
                        "proxy preview_rename_symbol returned invalid payload: {error}"
                    ),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from(
                    "proxy preview_rename_symbol returned an unexpected response",
                ),
                is_permission_denied: false,
            }),
        }
    }

    async fn rename_symbol(
        &self,
        path: String,
        line: u32,
        character: u32,
        new_name: String,
    ) -> Result<WorkspaceEditResult, ProxyToolError> {
        match self
            .call(ClientRequest::ProxyRenameSymbol { path, line, character, new_name })
            .await?
        {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy rename_symbol returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy rename_symbol returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn git_status(&self) -> Result<GitStatusResult, ProxyToolError> {
        proxy_value(self.call(ClientRequest::ProxyGitStatus).await?, "git_status")
    }

    async fn git_log(&self, limit: Option<u32>) -> Result<GitLogResult, ProxyToolError> {
        proxy_value(self.call(ClientRequest::ProxyGitLog { limit }).await?, "git_log")
    }

    async fn git_diff(&self) -> Result<GitDiffResult, ProxyToolError> {
        proxy_value(self.call(ClientRequest::ProxyGitDiff).await?, "git_diff")
    }

    async fn git_diff_staged(&self) -> Result<GitDiffResult, ProxyToolError> {
        proxy_value(self.call(ClientRequest::ProxyGitDiffStaged).await?, "git_diff_staged")
    }

    async fn git_diff_file(&self, path: String) -> Result<GitDiffResult, ProxyToolError> {
        proxy_value(self.call(ClientRequest::ProxyGitDiffFile { path }).await?, "git_diff_file")
    }

    async fn changed_files(&self) -> Result<ChangedFilesResult, ProxyToolError> {
        proxy_value(self.call(ClientRequest::ProxyChangedFiles).await?, "changed_files")
    }

    async fn review_context(&self) -> Result<ReviewContextResult, ProxyToolError> {
        proxy_value(self.call(ClientRequest::ProxyReviewContext).await?, "review_context")
    }

    async fn turn_evidence_summary(
        &self,
        session_id: Option<String>,
        turn_id: Option<u64>,
    ) -> Result<serde_json::Value, ProxyToolError> {
        let (thread, turn_id) = self.resolve_evidence_thread(session_id, turn_id)?;
        let summary = thread
            .evidence_summary(turn_id)
            .ok_or_else(|| Self::evidence_unavailable("turn evidence is missing or stale"))?;
        let expected_key =
            TurnKey::new(self.agent_id.clone(), thread.session_id.0.to_string(), turn_id);
        if summary.key != expected_key {
            return Err(Self::evidence_unavailable("turn ownership validation failed"));
        }
        serde_json::to_value(summary).map_err(|_| ProxyToolError {
            message: String::from("evidence_unavailable: turn summary serialization failed"),
            is_permission_denied: false,
        })
    }

    async fn project_instructions(&self) -> Result<ProjectInstructionsResult, ProxyToolError> {
        proxy_value(
            self.call(ClientRequest::ProxyProjectInstructions).await?,
            "project_instructions",
        )
    }

    async fn save_note(
        &self,
        key: String,
        content: String,
    ) -> Result<SessionNoteResult, ProxyToolError> {
        proxy_value(
            self.call(ClientRequest::ProxySaveNote { scope: self.scope.clone(), key, content })
                .await?,
            "save_note",
        )
    }

    async fn read_notes(&self) -> Result<SessionNotesResult, ProxyToolError> {
        proxy_value(
            self.call(ClientRequest::ProxyReadNotes { scope: self.scope.clone() }).await?,
            "read_notes",
        )
    }

    async fn read_note(&self, key: String) -> Result<SessionNoteResult, ProxyToolError> {
        proxy_value(
            self.call(ClientRequest::ProxyReadNote { scope: self.scope.clone(), key }).await?,
            "read_note",
        )
    }

    async fn update_note(
        &self,
        key: String,
        content: String,
    ) -> Result<SessionNoteResult, ProxyToolError> {
        proxy_value(
            self.call(ClientRequest::ProxyUpdateNote { scope: self.scope.clone(), key, content })
                .await?,
            "update_note",
        )
    }

    async fn delete_note(&self, key: String) -> Result<SessionNoteDeletion, ProxyToolError> {
        proxy_value(
            self.call(ClientRequest::ProxyDeleteNote { scope: self.scope.clone(), key }).await?,
            "delete_note",
        )
    }

    async fn remember_workspace_fact(
        &self,
        key: String,
        value: String,
    ) -> Result<WorkspaceFactMutationResult, ProxyToolError> {
        self.approve_workspace_memory_mutation(
            WorkspaceMemoryMutationOperation::Remember,
            key.clone(),
        )
        .await?;
        self.workspace_memory.remember(key, value, self.memory_source_id())
    }

    async fn replace_workspace_fact(
        &self,
        key: String,
        value: String,
    ) -> Result<WorkspaceFactMutationResult, ProxyToolError> {
        self.approve_workspace_memory_mutation(
            WorkspaceMemoryMutationOperation::Replace,
            key.clone(),
        )
        .await?;
        self.workspace_memory.replace(key, value, self.memory_source_id())
    }

    async fn verify_workspace_fact(
        &self,
        session_id: String,
        turn_id: u64,
        key: String,
    ) -> Result<WorkspaceFactMutationResult, ProxyToolError> {
        let (thread, resolved_turn_id) =
            self.resolve_evidence_thread(Some(session_id), Some(turn_id))?;
        if resolved_turn_id != turn_id {
            return Err(Self::evidence_unavailable("turn ownership validation failed"));
        }
        let evidence = thread
            .evidence_snapshot(turn_id)
            .ok_or_else(|| Self::evidence_unavailable("turn evidence is missing or stale"))?;
        let candidate = derive_workspace_verified_fact_candidates(&evidence)
            .map_err(|_| Self::evidence_unavailable("turn evidence is not fully verified"))?
            .into_iter()
            .find(|candidate| candidate.key == key)
            .ok_or_else(|| Self::evidence_unavailable("fact key is not derived from this turn"))?;
        self.approve_workspace_memory_mutation(WorkspaceMemoryMutationOperation::Verify, key)
            .await?;
        self.workspace_memory.promote_verified(candidate, &evidence)
    }

    async fn recall_workspace_facts(
        &self,
        query: String,
    ) -> Result<WorkspaceFactsResult, ProxyToolError> {
        self.workspace_memory.recall(query)
    }

    async fn read_workspace_fact(&self, key: String) -> Result<WorkspaceFact, ProxyToolError> {
        self.workspace_memory.read(key)
    }

    async fn forget_workspace_fact(
        &self,
        key: String,
    ) -> Result<WorkspaceFactMutationResult, ProxyToolError> {
        self.approve_workspace_memory_mutation(
            WorkspaceMemoryMutationOperation::Forget,
            key.clone(),
        )
        .await?;
        self.workspace_memory.forget(key)
    }

    async fn list_workspace_facts(
        &self,
        limit: u32,
    ) -> Result<WorkspaceFactsResult, ProxyToolError> {
        self.workspace_memory.list(limit as usize)
    }

    async fn retract_workspace_fact(
        &self,
        key: String,
    ) -> Result<WorkspaceFactMutationResult, ProxyToolError> {
        self.approve_workspace_memory_mutation(
            WorkspaceMemoryMutationOperation::Forget,
            format!("retract:{key}"),
        )
        .await?;
        self.workspace_memory.retract(key)
    }

    async fn export_workspace_memory(
        &self,
        include_values: bool,
    ) -> Result<serde_json::Value, ProxyToolError> {
        self.approve_workspace_memory_mutation(
            WorkspaceMemoryMutationOperation::Remember,
            format!("export:include_values={include_values}"),
        )
        .await?;
        self.workspace_memory.export(include_values)
    }

    async fn import_workspace_memory(
        &self,
        export_json: String,
    ) -> Result<serde_json::Value, ProxyToolError> {
        let export = WorkspaceMemoryHost::decode_import(&export_json)?;
        let metadata = format!(
            "import:schema={}:facts={}:redacted={}",
            export.schema_version,
            export.facts.len(),
            export.redacted
        );
        self.approve_workspace_memory_mutation(
            WorkspaceMemoryMutationOperation::Remember,
            metadata,
        )
        .await?;
        self.workspace_memory.import(export)
    }

    async fn clear_workspace_memory(&self) -> Result<serde_json::Value, ProxyToolError> {
        self.approve_workspace_memory_mutation(
            WorkspaceMemoryMutationOperation::Forget,
            "clear:workspace".to_string(),
        )
        .await?;
        self.workspace_memory.clear()
    }

    async fn file_dependency_map(
        &self,
        path: String,
    ) -> Result<FileDependencyMapResult, ProxyToolError> {
        proxy_value(
            self.call(ClientRequest::ProxyFileDependencyMap { path }).await?,
            "file_dependency_map",
        )
    }

    async fn symbol_dependency_map(
        &self,
        path: String,
        line: u32,
        character: u32,
    ) -> Result<SymbolDependencyMapResult, ProxyToolError> {
        proxy_value(
            self.call(ClientRequest::ProxySymbolDependencyMap { path, line, character }).await?,
            "symbol_dependency_map",
        )
    }

    async fn read_text_file(
        &self,
        path: String,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String, ProxyToolError> {
        let mut request =
            ee_agent_protocol::ReadTextFileRequest::new(SessionId::new(self.scope.clone()), path);
        request.line = line;
        request.limit = limit;
        match self.call(ClientRequest::ReadTextFile(request)).await? {
            ClientRequestResponse::ReadTextFile(response) => Ok(response.content),
            _ => Err(ProxyToolError {
                message: String::from("proxy read returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn write_text_file(&self, path: String, content: String) -> Result<(), ProxyToolError> {
        let request = ee_agent_protocol::WriteTextFileRequest::new(
            SessionId::new(self.scope.clone()),
            path,
            content,
        );
        match self.call(ClientRequest::WriteTextFile(request)).await? {
            ClientRequestResponse::WriteTextFile(_) => Ok(()),
            _ => Err(ProxyToolError {
                message: String::from("proxy write returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    async fn terminal_create(
        &self,
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
        env: Vec<(String, String)>,
    ) -> Result<String, ProxyToolError> {
        self.proxy_terminal_create(command, args, cwd, env).await
    }

    async fn terminal_output(
        &self,
        terminal_id: String,
    ) -> Result<TerminalOutputResult, ProxyToolError> {
        self.proxy_terminal_output(terminal_id).await
    }

    async fn terminal_output_since(
        &self,
        terminal_id: String,
        since_seq: u64,
    ) -> Result<TerminalOutputResult, ProxyToolError> {
        self.proxy_terminal_output_since(terminal_id, since_seq).await
    }

    async fn terminal_wait(
        &self,
        terminal_id: String,
    ) -> Result<TerminalWaitResult, ProxyToolError> {
        self.proxy_terminal_wait(terminal_id).await
    }

    async fn terminal_wait_long(
        &self,
        terminal_id: String,
        timeout_ms: u64,
    ) -> Result<TerminalWaitResult, ProxyToolError> {
        self.proxy_terminal_wait_long(terminal_id, timeout_ms).await
    }

    async fn terminal_kill(&self, terminal_id: String) -> Result<(), ProxyToolError> {
        self.proxy_terminal_kill(terminal_id).await
    }

    async fn terminal_release(&self, terminal_id: String) -> Result<(), ProxyToolError> {
        self.proxy_terminal_release(terminal_id).await
    }

    async fn terminal_open(&self, request: TerminalOpenParams) -> Result<String, ProxyToolError> {
        self.proxy_terminal_open(request).await
    }

    async fn terminal_list(&self) -> Result<TerminalListResult, ProxyToolError> {
        self.proxy_terminal_list().await
    }

    async fn terminal_input(
        &self,
        terminal_id: String,
        input: String,
    ) -> Result<TerminalInputResult, ProxyToolError> {
        self.proxy_terminal_input(terminal_id, input).await
    }

    async fn terminal_resize(
        &self,
        terminal_id: String,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalResizeResult, ProxyToolError> {
        self.proxy_terminal_resize(terminal_id, cols, rows).await
    }

    async fn terminal_screen(
        &self,
        terminal_id: String,
    ) -> Result<TerminalScreenResult, ProxyToolError> {
        self.proxy_terminal_screen(terminal_id).await
    }

    async fn terminal_wait_activity(
        &self,
        terminal_id: String,
        timeout_ms: u64,
        after_seq: Option<u64>,
        after_revision: Option<u64>,
    ) -> Result<TerminalWaitActivityResult, ProxyToolError> {
        self.proxy_terminal_wait_activity(terminal_id, timeout_ms, after_seq, after_revision).await
    }

    fn diagnostics(&self) -> Vec<String> {
        // Bounded, redacted stderr diagnostics of the agent connection itself
        // (the stderr reader enforces the line/byte caps and the agent host
        // redacts secrets before they reach the UI).
        self.process
            .lock()
            .expect("agent process poisoned")
            .as_ref()
            .map_or_else(Vec::new, AgentProcess::stderr_snapshot)
    }
}
