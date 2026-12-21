//! `impl App`: git, review-context, code-action, rename, and dependency-map proxies.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ee_agent_host::{AgentError, ClientRequestResponse, ClientRequestResult};
use tokio::sync::oneshot;

use super::super::*;

use super::app_proxy::git_repository_at;
use super::app_search::{
    PROXY_DIAGNOSTICS_LIMIT, PROXY_REVIEW_SYMBOL_FILE_LIMIT, paths_equivalent,
};
use super::approval::{PreparedWrite, ProxyWriteSpec, WriteExpectation, WriteReplyKind};
use super::prompt::ApprovalPrompt;
use super::read::OpenBufferWholeText;
use super::write::{apply_planned_text_edits_to_content, buffer_saved_state, text_revision_id};

pub(super) fn git_status_value_at(root: &Path) -> Result<serde_json::Value, AgentError> {
    let report = git_repository_at(root)?
        .status(crate::git::GitReadLimits::default())
        .map_err(|error| AgentError::HandlerError(format!("Git status failed: {error}")))?;
    let result = ee_mcp::GitStatusResult {
        repo_root: report.repo_root.display().to_string(),
        branch: report.branch,
        detached: report.detached,
        staged: report.staged.into_iter().map(|path| path.to_string_lossy().into_owned()).collect(),
        unstaged: report
            .unstaged
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect(),
        untracked: report
            .untracked
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect(),
        conflicts: report
            .conflicts
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect(),
        file_limit: u32::try_from(report.file_limit).unwrap_or(u32::MAX),
        returned_file_count: u32::try_from(report.returned_file_count).unwrap_or(u32::MAX),
        total_file_count: u32::try_from(report.total_file_count).unwrap_or(u32::MAX),
        omitted_file_count: u32::try_from(report.omitted_file_count).unwrap_or(u32::MAX),
        truncated: report.truncated,
    };
    serde_json::to_value(result).map_err(|error| AgentError::HandlerError(error.to_string()))
}

pub(super) fn git_log_value_at(
    root: &Path,
    limit: Option<u32>,
) -> Result<serde_json::Value, AgentError> {
    let limit = limit.map_or(crate::git::DEFAULT_GIT_LOG_LIMIT, |limit| limit as usize);
    let report = git_repository_at(root)?
        .log(limit)
        .map_err(|error| AgentError::HandlerError(format!("Git log failed: {error}")))?;
    let result = ee_mcp::GitLogResult {
        entries: report
            .entries
            .into_iter()
            .map(|entry| ee_mcp::GitLogEntry {
                commit: entry.commit,
                author: entry.author,
                date: entry.date,
                subject: entry.subject,
            })
            .collect(),
        limit: u32::try_from(report.limit).unwrap_or(u32::MAX),
        truncated: report.truncated,
    };
    serde_json::to_value(result).map_err(|error| AgentError::HandlerError(error.to_string()))
}

pub(super) fn git_diff_value_at(root: &Path) -> Result<serde_json::Value, AgentError> {
    let diff = git_repository_at(root)?
        .unstaged_diff(crate::git::GitReadLimits::default())
        .map_err(|error| AgentError::HandlerError(format!("Git diff failed: {error}")))?;
    git_diff_value(diff)
}

pub(super) fn git_diff_staged_value_at(root: &Path) -> Result<serde_json::Value, AgentError> {
    let diff = git_repository_at(root)?
        .staged_diff(crate::git::GitReadLimits::default())
        .map_err(|error| AgentError::HandlerError(format!("Git staged diff failed: {error}")))?;
    git_diff_value(diff)
}

pub(super) fn git_diff_file_value_at(
    root: &Path,
    path: &Path,
) -> Result<serde_json::Value, AgentError> {
    let diff = git_repository_at(root)?
        .unstaged_diff_for_path(path, crate::git::GitReadLimits::default())
        .map_err(|error| AgentError::HandlerError(format!("Git file diff failed: {error}")))?;
    git_diff_value(diff)
}

fn git_diff_value(diff: crate::git::GitDiff) -> Result<serde_json::Value, AgentError> {
    serde_json::to_value(ee_mcp::GitDiffResult {
        diff: diff.text,
        bytes_returned: u64::try_from(diff.bytes_returned).unwrap_or(u64::MAX),
        byte_limit: u64::try_from(diff.byte_limit).unwrap_or(u64::MAX),
        truncated: diff.truncated,
    })
    .map_err(|error| AgentError::HandlerError(error.to_string()))
}

pub(super) struct GitOpenBufferState {
    pub(super) path: PathBuf,
    pub(super) canonical: Option<PathBuf>,
    pub(super) dirty: bool,
    pub(super) saved: bool,
}

pub(super) fn git_changed_files_result_at(
    root: &Path,
    open_buffers: &[GitOpenBufferState],
) -> Result<ee_mcp::ChangedFilesResult, AgentError> {
    let repository = git_repository_at(root)?;
    let report = repository
        .status(crate::git::GitReadLimits::default())
        .map_err(|error| AgentError::HandlerError(format!("Git status failed: {error}")))?;
    let mut files = BTreeMap::<PathBuf, ee_mcp::ChangedFileEntry>::new();
    let mut insert_status =
        |path: &Path, staged: bool, unstaged: bool, untracked: bool, conflicted: bool| {
            let path = report.repo_root.join(path);
            let entry = files.entry(path.clone()).or_insert_with(|| ee_mcp::ChangedFileEntry {
                path: path.display().to_string(),
                staged: false,
                unstaged: false,
                untracked: false,
                conflicted: false,
                dirty: false,
                saved: true,
            });
            entry.staged |= staged;
            entry.unstaged |= unstaged;
            entry.untracked |= untracked;
            entry.conflicted |= conflicted;
        };
    for path in &report.staged {
        insert_status(path, true, false, false, false);
    }
    for path in &report.unstaged {
        insert_status(path, false, true, false, false);
    }
    for path in &report.untracked {
        insert_status(path, false, false, true, false);
    }
    for path in &report.conflicts {
        insert_status(path, false, false, false, true);
    }
    for buffer in open_buffers {
        let canonical = if buffer.path.starts_with(repository.root()) {
            buffer.path.clone()
        } else {
            buffer.canonical.clone().unwrap_or_else(|| buffer.path.clone())
        };
        if !canonical.starts_with(repository.root()) {
            continue;
        }
        let entry = files.entry(canonical.clone()).or_insert_with(|| ee_mcp::ChangedFileEntry {
            path: canonical.display().to_string(),
            staged: false,
            unstaged: false,
            untracked: false,
            conflicted: false,
            dirty: false,
            saved: true,
        });
        entry.dirty = buffer.dirty;
        entry.saved = buffer.saved;
    }
    let file_limit = report.file_limit;
    let mut files = files.into_values().collect::<Vec<_>>();
    files.sort_by(|left, right| left.path.cmp(&right.path));
    files.retain(|entry| {
        entry.staged || entry.unstaged || entry.untracked || entry.conflicted || entry.dirty
    });
    let total_file_count = report.total_file_count.max(files.len());
    files.truncate(file_limit);
    let omitted_file_count = total_file_count.saturating_sub(files.len());
    Ok(ee_mcp::ChangedFilesResult {
        files,
        file_limit: u32::try_from(file_limit).unwrap_or(u32::MAX),
        total_file_count: u32::try_from(total_file_count).unwrap_or(u32::MAX),
        omitted_file_count: u32::try_from(omitted_file_count).unwrap_or(u32::MAX),
        truncated: report.truncated || omitted_file_count > 0,
    })
}

impl App {
    pub(crate) fn proxy_git_diff(&self) -> Result<serde_json::Value, AgentError> {
        git_diff_value_at(&self.proxy_git_root()?)
    }

    pub(crate) fn proxy_git_diff_staged(&self) -> Result<serde_json::Value, AgentError> {
        git_diff_staged_value_at(&self.proxy_git_root()?)
    }

    pub(super) fn git_open_buffer_states(&self) -> Vec<GitOpenBufferState> {
        let snapshot = self.bridge_path_snapshot();
        self.backend
            .all_bufs()
            .iter()
            .filter_map(|buffer| {
                let path = buffer.path.clone()?;
                let canonical = snapshot
                    .open_buffers
                    .iter()
                    .find(|entry| entry.buffer_id == buffer.id)
                    .and_then(|entry| entry.canonical_path.clone());
                Some(GitOpenBufferState {
                    path,
                    canonical,
                    dirty: !buffer.pristine,
                    saved: buffer_saved_state(buffer),
                })
            })
            .collect()
    }

    pub(super) fn proxy_changed_files_result(
        &self,
    ) -> Result<ee_mcp::ChangedFilesResult, AgentError> {
        git_changed_files_result_at(&self.proxy_git_root()?, &self.git_open_buffer_states())
    }

    /// Builds review changed-file and diagnostic evidence synchronously.  This
    /// path is bounded and never performs plugin round trips or UI-thread
    /// polling; callers that need full document symbols use the deferred
    /// `ReviewContext` proxy path.
    pub(super) fn proxy_review_context_base(
        &self,
    ) -> Result<(ee_mcp::ChangedFilesResult, ee_mcp::DiagnosticsResult, Vec<String>), AgentError>
    {
        let changed_files = self.proxy_changed_files_result()?;
        let changed_paths =
            changed_files.files.iter().map(|entry| entry.path.as_str()).collect::<BTreeSet<_>>();
        let mut diagnostics = self
            .proxy_diagnostic_entries(None)
            .into_iter()
            .filter(|entry| changed_paths.contains(entry.path.as_str()))
            .collect::<Vec<_>>();
        diagnostics.sort_by(|left, right| {
            left.path
                .cmp(&right.path)
                .then(left.range.start_line.cmp(&right.range.start_line))
                .then(left.range.start_character.cmp(&right.range.start_character))
        });
        let diagnostic_total = u32::try_from(diagnostics.len()).unwrap_or(u32::MAX);
        let diagnostics_truncated = diagnostics.len() > PROXY_DIAGNOSTICS_LIMIT;
        diagnostics.truncate(PROXY_DIAGNOSTICS_LIMIT);
        let diagnostics = ee_mcp::DiagnosticsResult {
            diagnostics,
            truncated: diagnostics_truncated,
            total: diagnostic_total,
        };
        let test_suggestions = self.proxy_git_repository().map_or_else(
            |_| Vec::new(),
            |repository| {
                if repository.root().join("Cargo.toml").is_file() {
                    vec![String::from("cargo test --quiet")]
                } else {
                    Vec::new()
                }
            },
        );
        Ok((changed_files, diagnostics, test_suggestions))
    }

    /// Synchronous bounded review context.  Nearby symbols are intentionally
    /// omitted here (reported as truncated when candidates exist) because
    /// fetching them requires an asynchronous plugin round trip; the MCP
    /// `ReviewContext` tool serves the complete deferred result.
    pub(crate) fn proxy_review_context(&self) -> Result<serde_json::Value, AgentError> {
        let (changed_files, diagnostics, test_suggestions) = self.proxy_review_context_base()?;
        let has_open_candidate = changed_files
            .files
            .iter()
            .take(PROXY_REVIEW_SYMBOL_FILE_LIMIT)
            .any(|entry| self.buffer_id_for_path(Path::new(&entry.path)).is_some());
        let symbols_truncated =
            has_open_candidate || changed_files.files.len() > PROXY_REVIEW_SYMBOL_FILE_LIMIT;
        let nearby_symbols = Vec::new();
        serde_json::to_value(ee_mcp::ReviewContextResult {
            changed_files,
            diagnostics,
            nearby_symbols,
            symbols_truncated,
            test_suggestions,
        })
        .map_err(|error| AgentError::HandlerError(error.to_string()))
    }

    pub(super) fn current_proxy_edit_result(
        &mut self,
        path: &Path,
        edit_count: u32,
    ) -> Result<ee_mcp::EditTextResult, AgentError> {
        let open_state = self
            .backend
            .all_bufs()
            .iter()
            .find(|buf| {
                buf.path.as_deref().is_some_and(|candidate| paths_equivalent(candidate, path))
            })
            .map(|buf| (!buf.pristine, buffer_saved_state(buf)));
        if let Some((dirty, saved)) = open_state {
            let content = match self.resolve_open_buffer_whole_text(path)? {
                OpenBufferWholeText::Content(content) => content,
                OpenBufferWholeText::Vlf => {
                    return Err(AgentError::invalid_params(
                        "full-buffer access is not supported for very large file buffers",
                    ));
                }
                OpenBufferWholeText::Missing => std::fs::read_to_string(path).map_err(|error| {
                    AgentError::Io(format!("cannot read {}: {error}", path.display()))
                })?,
            };
            return Ok(ee_mcp::EditTextResult {
                changed_file: path.display().to_string(),
                byte_count: u64::try_from(content.len()).unwrap_or(u64::MAX),
                edit_count,
                new_revision: text_revision_id(&content),
                saved,
                dirty,
            });
        }
        let content = std::fs::read_to_string(path)
            .map_err(|error| AgentError::Io(format!("cannot read {}: {error}", path.display())))?;
        Ok(ee_mcp::EditTextResult {
            changed_file: path.display().to_string(),
            byte_count: u64::try_from(content.len()).unwrap_or(u64::MAX),
            edit_count,
            new_revision: text_revision_id(&content),
            saved: true,
            dirty: false,
        })
    }

    pub(super) fn prepare_planned_file_write(
        &mut self,
        path: &Path,
        edits: &[ee_mcp::PlannedTextEdit],
    ) -> Result<PreparedWrite, AgentError> {
        let (content, revision) = self.read_current_text(path)?;
        let next = apply_planned_text_edits_to_content(&content, edits)?;
        Ok(PreparedWrite {
            path: path.to_path_buf(),
            content: next,
            tool_call_id: None,
            expectation: WriteExpectation::ExpectRevision(revision),
            reply_kind: WriteReplyKind::ProxyStructured,
            proxy_edit_count: u32::try_from(edits.len()).unwrap_or(u32::MAX),
        })
    }

    pub(super) fn queue_proxy_apply_code_action(
        &mut self,
        path: &str,
        action_id: &str,
        route: crate::app::agents_mcp::ProxyRoute,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let Some(cached) = self.agents.mcp.proxy_code_actions.get(action_id).cloned() else {
            let _ = reply
                .send(Err(AgentError::invalid_params(format!("unknown action_id: {action_id}"))));
            return;
        };
        if cached.path != path {
            let _ = reply
                .send(Err(AgentError::invalid_params("action_id was listed for a different path")));
            return;
        }
        if cached.has_command {
            let _ = reply.send(Err(AgentError::invalid_params(
                "code actions that require executeCommand are not supported yet",
            )));
            return;
        }
        let path = PathBuf::from(path);
        match self.prepare_planned_file_write(&path, &cached.edits) {
            Ok(prepared) => {
                let unchanged =
                    self.read_current_text(&path).is_ok_and(|(text, _)| prepared.content == text);
                if unchanged {
                    let result = self.current_proxy_edit_result(&path, prepared.proxy_edit_count);
                    let _ = reply
                        .send(result.map(|value| ClientRequestResponse::ProxyValue(json!(value))));
                    return;
                }
                let detail = format!(
                    "{} ({} bytes, {} edit{})",
                    path.display(),
                    prepared.content.len(),
                    prepared.proxy_edit_count,
                    if prepared.proxy_edit_count == 1 { "" } else { "s" }
                );
                let spec = ProxyWriteSpec {
                    title: String::from("ee_apply_code_action"),
                    detail,
                    prepared,
                };
                let mcp = self.mcp_invocation_for_tool(
                    "ee_apply_code_action",
                    json!({ "action_id": action_id, "path": path }),
                    route,
                );
                self.request_bridge_approval(ApprovalPrompt::proxy_write(spec, mcp, true, reply));
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    pub(super) fn proxy_symbol_dependency_map(
        &mut self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<serde_json::Value, AgentError> {
        if !path.is_absolute() {
            return Err(AgentError::invalid_params("path must be absolute"));
        }
        let canonical = std::fs::canonicalize(path).map_err(|error| {
            AgentError::Io(format!("cannot resolve symbol-dependency path: {error}"))
        })?;
        if !self.path_in_read_scope(&canonical) {
            return Err(AgentError::invalid_params("path outside allowed workspace"));
        }
        let buffer_id = self.ensure_proxy_buffer(&canonical)?;
        let buffer =
            self.backend.all_bufs().iter().find(|buffer| buffer.id == buffer_id).ok_or_else(
                || AgentError::HandlerError("opened buffer is unavailable".to_string()),
            )?;
        let language_id = self.buffer_language_id(buffer).ok_or_else(|| {
            AgentError::HandlerError(
                "dependency_index_unavailable: buffer language is unavailable".to_string(),
            )
        })?;
        self.backend
            .symbol_dependency_map(
                buffer_id,
                canonical.display().to_string(),
                line,
                character,
                language_id,
            )
            .map_err(|error| AgentError::HandlerError(error.to_string()))
    }

    pub(super) fn proxy_file_dependency_map(
        &self,
        path: &Path,
    ) -> Result<serde_json::Value, AgentError> {
        if !path.is_absolute() {
            return Err(AgentError::invalid_params("path must be absolute"));
        }
        let canonical = std::fs::canonicalize(path).map_err(|error| {
            AgentError::Io(format!("cannot resolve dependency-map path: {error}"))
        })?;
        if !self.path_in_read_scope(&canonical) {
            return Err(AgentError::invalid_params("path outside allowed workspace"));
        }
        serde_json::to_value(crate::app::agent_knowledge::unavailable_dependency_map(canonical))
            .map_err(|error| AgentError::HandlerError(error.to_string()))
    }

    pub(super) fn proxy_workspace_roots(&self) -> Result<serde_json::Value, AgentError> {
        let roots = self
            .canonical_workspace_roots()
            .into_iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>();
        let active_root = self.active_root_path().map(|path| path.display().to_string());
        let active_file = self.active_file_path().and_then(|path| {
            std::fs::canonicalize(&path)
                .ok()
                .or_else(|| path.is_absolute().then_some(path))
                .map(|path| path.display().to_string())
        });
        let additional_directories = roots.iter().skip(1).cloned().collect::<Vec<_>>();
        serde_json::to_value(ee_mcp::WorkspaceRootsResult {
            roots,
            active_root,
            active_file,
            additional_directories,
        })
        .map_err(|error| AgentError::HandlerError(error.to_string()))
    }
}
