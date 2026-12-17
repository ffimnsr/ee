//! `impl App`: proxy tool invocation, buffer/file payloads, diagnostics.

use std::path::{Path, PathBuf};

use ee_agent_host::{AgentError, ClientRequestResponse, ClientRequestResult};
use ee_agent_protocol::{ReadTextFileRequest, SessionId};
use tokio::sync::oneshot;

use super::super::*;

use crate::policy::{McpInvocation, TrustCategory};

use super::app_search::{PROXY_DIAGNOSTICS_LIMIT, paths_equivalent};
use super::approval::{PreparedWrite, ProxyWriteSpec, WriteExpectation, WriteReplyKind};
use super::prompt::ApprovalPrompt;
use super::read::read_disk_text_window;
use super::write::buffer_revision_id;

impl App {
    /// Validated generic MCP invocation for any stable manifest tool.
    /// Exact always-allow rules remain separately gated by
    /// `exact_trust_eligible`; this identity also feeds server trust and
    /// persistent deny matching.
    pub(super) fn mcp_invocation_for_tool(
        &self,
        tool: &str,
        arguments: serde_json::Value,
        route: crate::app::agents_mcp::ProxyRoute,
    ) -> Option<McpInvocation> {
        let governance = ee_mcp::governance(tool)?;
        let arguments_json =
            crate::policy::rules::canonicalize_arguments_json(&arguments.to_string()).ok()?;
        let category = match governance.side_effect {
            ee_mcp::SideEffectClass::Read => TrustCategory::Read,
            ee_mcp::SideEffectClass::Write => TrustCategory::WriteModify,
            ee_mcp::SideEffectClass::Execute => TrustCategory::Execute,
            ee_mcp::SideEffectClass::Unknown => TrustCategory::Unknown,
        };
        Some(McpInvocation {
            workspace: self.primary_workspace_identity(),
            agent: None,
            transport: route.transport_kind(),
            transport_identity: route.transport_identity().to_string(),
            server: String::from("ee"),
            tool: tool.to_string(),
            tool_schema_version: ee_mcp::classify::EE_TOOL_SCHEMA_VERSION,
            category,
            arguments_json,
        })
    }

    /// MCP invocation for a content-bearing write. Arguments stay
    /// path-only because server grants and deny rules never persist file
    /// contents.
    pub(super) fn mcp_write_invocation(
        &self,
        tool: &str,
        path: &Path,
        route: crate::app::agents_mcp::ProxyRoute,
    ) -> Option<McpInvocation> {
        self.mcp_invocation_for_tool(tool, json!({ "path": path }), route)
    }

    /// MCP invocation for an MCP-originated filesystem mutation.
    pub(super) fn mcp_filesystem_invocation(
        &self,
        operation: &crate::app::agent_filesystem::FilesystemOperation,
        route: crate::app::agents_mcp::ProxyRoute,
    ) -> Option<McpInvocation> {
        use crate::app::agent_filesystem::FilesystemOperation;
        let (category, arguments) = match operation {
            FilesystemOperation::CreateDirectory { path } => {
                (TrustCategory::WriteCreate, json!({ "path": path }))
            }
            FilesystemOperation::DeletePath { path } => {
                (TrustCategory::Delete, json!({ "path": path }))
            }
            FilesystemOperation::CopyPath { source, destination } => (
                TrustCategory::WriteCreate,
                json!({ "source_path": source, "destination_path": destination }),
            ),
            FilesystemOperation::MovePath { source, destination } => (
                TrustCategory::WriteModify,
                json!({ "source_path": source, "destination_path": destination }),
            ),
        };
        self.mcp_invocation_for_tool(operation.tool_name(), arguments, route).map(
            |mut invocation| {
                invocation.category = category;
                invocation
            },
        )
    }

    pub(super) fn queue_proxy_replace_text(
        &mut self,
        path: &str,
        old_text: &str,
        new_text: &str,
        route: crate::app::agents_mcp::ProxyRoute,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let path = PathBuf::from(path);
        match self.prepare_replace_text(&path, old_text, new_text) {
            Ok((content, expectation)) => {
                let always_allowed =
                    self.native_write_always_allowed(&path, &content, &expectation);
                let mcp = self.mcp_write_invocation("ee_replace_text", &path, route);
                let spec = ProxyWriteSpec {
                    title: String::from("ee_replace_text"),
                    detail: format!("{} ({} bytes, 1 edit)", path.display(), content.len()),
                    prepared: PreparedWrite {
                        path,
                        content,
                        tool_call_id: None,
                        expectation,
                        reply_kind: WriteReplyKind::ProxyStructured,
                        proxy_edit_count: 1,
                    },
                };
                self.request_bridge_approval(ApprovalPrompt::proxy_write(
                    spec,
                    mcp,
                    always_allowed,
                    reply,
                ))
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    pub(super) fn queue_proxy_apply_patch(
        &mut self,
        path: &str,
        edits: &[ee_agent_host::ProxyTextEdit],
        route: crate::app::agents_mcp::ProxyRoute,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let path = PathBuf::from(path);
        match self.prepare_apply_patch(&path, edits) {
            Ok((content, expectation)) => {
                let edit_count = u32::try_from(edits.len()).unwrap_or(u32::MAX);
                let detail = format!(
                    "{} ({} bytes, {} edit{})",
                    path.display(),
                    content.len(),
                    edit_count,
                    if edit_count == 1 { "" } else { "s" }
                );
                let always_allowed =
                    self.native_write_always_allowed(&path, &content, &expectation);
                let mcp = self.mcp_write_invocation("ee_apply_patch", &path, route);
                let spec = ProxyWriteSpec {
                    title: String::from("ee_apply_patch"),
                    detail,
                    prepared: PreparedWrite {
                        path,
                        content,
                        tool_call_id: None,
                        expectation,
                        reply_kind: WriteReplyKind::ProxyStructured,
                        proxy_edit_count: edit_count,
                    },
                };
                self.request_bridge_approval(
                    ApprovalPrompt::proxy_write(spec, mcp, always_allowed, reply).with_patch_edits(
                        edits
                            .iter()
                            .map(|edit| (edit.old_text.clone(), edit.new_text.clone()))
                            .collect(),
                    ),
                )
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    pub(super) fn queue_proxy_filesystem(
        &mut self,
        operation: crate::app::agent_filesystem::FilesystemOperation,
        mcp: Option<McpInvocation>,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        // Application safeguards inspect typed paths before ordinary validation;
        // executor validates again immediately before mutation.
        if let Some(path) = self
            .backend
            .all_bufs()
            .iter()
            .filter_map(|buffer| buffer.path.as_deref())
            .find(|path| operation.affected_open_path(path))
        {
            let _ = reply.send(Err(AgentError::invalid_params(format!(
                "filesystem operation affects open buffer: {}",
                path.display()
            ))));
            return;
        }
        let mut prompt = ApprovalPrompt::filesystem(operation, reply);
        prompt.mcp = mcp;
        self.request_bridge_approval(prompt);
    }

    pub(super) fn apply_proxy_filesystem(
        &mut self,
        operation: crate::app::agent_filesystem::FilesystemOperation,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        if reply.is_closed() {
            return;
        }
        if let Some(path) = self
            .backend
            .all_bufs()
            .iter()
            .filter_map(|buffer| buffer.path.as_deref())
            .find(|path| operation.affected_open_path(path))
        {
            let _ = reply.send(Err(AgentError::invalid_params(format!(
                "filesystem operation affects open buffer: {}",
                path.display()
            ))));
            return;
        }
        match crate::app::agent_filesystem::execute(&operation, &self.allowed_fs_roots()) {
            Ok(result) => match serde_json::to_value(result) {
                Ok(value) => {
                    let _ = reply.send(Ok(ClientRequestResponse::ProxyValue(value)));
                }
                Err(error) => {
                    let _ = reply.send(Err(AgentError::HandlerError(format!(
                        "filesystem result serialization failed: {error}"
                    ))));
                }
            },
            Err(error) => {
                let _ = reply.send(Err(AgentError::Io(format!(
                    "{} failed: {error}",
                    operation.tool_name()
                ))));
            }
        }
    }

    pub(super) fn queue_proxy_create_text_file(
        &mut self,
        path: &str,
        content: &str,
        route: crate::app::agents_mcp::ProxyRoute,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let path = PathBuf::from(path);
        if let Err(error) = self.validate_workspace_write_path(&path) {
            let _ = reply.send(Err(error));
            return;
        }
        match self.current_text_revision(&path) {
            Ok(Some(_)) => {
                let _ = reply.send(Err(AgentError::invalid_params(format!(
                    "target already exists: {}",
                    path.display()
                ))));
            }
            Ok(None) => {
                let created = content.to_string();
                let always_allowed = self.native_write_always_allowed(
                    &path,
                    &created,
                    &WriteExpectation::MustNotExist,
                );
                let mcp = self.mcp_write_invocation("ee_create_text_file", &path, route);
                let spec = ProxyWriteSpec {
                    title: String::from("ee_create_text_file"),
                    detail: format!("{} ({} bytes, 1 edit)", path.display(), created.len()),
                    prepared: PreparedWrite {
                        path,
                        content: created,
                        tool_call_id: None,
                        expectation: WriteExpectation::MustNotExist,
                        reply_kind: WriteReplyKind::ProxyStructured,
                        proxy_edit_count: 1,
                    },
                };
                self.request_bridge_approval(ApprovalPrompt::proxy_write(
                    spec,
                    mcp,
                    always_allowed,
                    reply,
                ))
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    pub(super) fn queue_proxy_overwrite_text_file(
        &mut self,
        path: &str,
        content: &str,
        route: crate::app::agents_mcp::ProxyRoute,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let path = PathBuf::from(path);
        if let Err(error) = self.validate_workspace_write_path(&path) {
            let _ = reply.send(Err(error));
            return;
        }
        match self.current_text_revision(&path) {
            Ok(Some(revision)) => {
                let updated = content.to_string();
                let expectation = WriteExpectation::ExpectRevision(revision);
                let always_allowed =
                    self.native_write_always_allowed(&path, &updated, &expectation);
                let mcp = self.mcp_write_invocation("ee_overwrite_text_file", &path, route);
                let spec = ProxyWriteSpec {
                    title: String::from("ee_overwrite_text_file"),
                    detail: format!("{} ({} bytes, 1 edit)", path.display(), updated.len()),
                    prepared: PreparedWrite {
                        path,
                        content: updated,
                        tool_call_id: None,
                        expectation,
                        reply_kind: WriteReplyKind::ProxyStructured,
                        proxy_edit_count: 1,
                    },
                };
                self.request_bridge_approval(ApprovalPrompt::proxy_write(
                    spec,
                    mcp,
                    always_allowed,
                    reply,
                ))
            }
            Ok(None) => {
                let _ = reply.send(Err(AgentError::invalid_params(format!(
                    "target does not exist: {}",
                    path.display()
                ))));
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    pub(super) fn proxy_read_buffer(
        &mut self,
        path: &Path,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<serde_json::Value, AgentError> {
        let mut request = ReadTextFileRequest::new(SessionId::new("proxy"), path.to_path_buf());
        request.line = line;
        request.limit = limit;
        let text = if let Some(buf) = self
            .backend
            .all_bufs()
            .iter()
            .find(|buf| buf.path.as_deref().is_some_and(|p| paths_equivalent(p, path)))
        {
            self.read_from_buffer(buf, &request)?.0
        } else {
            if !path.is_absolute() {
                return Err(AgentError::invalid_params("path must be absolute"));
            }
            if !self.path_in_read_scope(path) {
                return Err(AgentError::invalid_params(format!(
                    "path outside allowed workspace: {}",
                    path.display()
                )));
            }
            read_disk_text_window(path, line, limit)?
        };
        Ok(serde_json::Value::String(text))
    }

    pub(super) fn buffer_language_id(&self, buf: &crate::buffer::BufState) -> Option<String> {
        self.syntax_overrides
            .get(&buf.id)
            .cloned()
            .or_else(|| {
                buf.path
                    .as_deref()
                    .and_then(xi_core_lib::tree_sitter_support::language_name_for_path)
            })
            .or_else(|| self.highlighter.syntax_name_for_path(buf.path.as_deref()))
    }

    fn buffer_selection_summary(&mut self, view_id: &str, cursor: usize) -> String {
        let selections = match self.backend.selections_preview_for_view(view_id) {
            Ok(selections) => selections,
            Err(_) => return String::from("selection unavailable"),
        };
        if selections.is_empty() {
            return String::from("cursor only");
        }
        let selection = selections
            .into_iter()
            .find(|selection| {
                let start = selection.start.min(selection.end);
                let end = selection.start.max(selection.end);
                selection.end == cursor
                    || selection.start == cursor
                    || (start <= cursor && cursor <= end)
            })
            .unwrap_or(SelectionRange { start: cursor, end: cursor });
        let start = selection.start.min(selection.end);
        let end = selection.start.max(selection.end);
        if start == end {
            format!("cursor at offset {start}")
        } else {
            format!("offsets {start}..{end}")
        }
    }

    pub(super) fn proxy_open_buffers(&mut self) -> Result<serde_json::Value, AgentError> {
        let active_id = self.backend.active().id;
        let snapshot = self
            .backend
            .all_bufs()
            .iter()
            .filter_map(|buf| {
                let path = buf.path.as_ref()?;
                let line = buf.cursor_line.min(buf.line_count().saturating_sub(1));
                let cursor = buf.line_start_offset(line).unwrap_or(0)
                    + buf.get_line(line).map(|text| buf.cursor_col.min(text.len())).unwrap_or(0);
                Some((
                    buf.view_id.clone(),
                    path.display().to_string(),
                    !buf.pristine,
                    buffer_revision_id(buf),
                    format!("line {}, column {}", buf.cursor_line + 1, buf.cursor_col + 1),
                    self.buffer_language_id(buf),
                    buf.id == active_id,
                    cursor,
                ))
            })
            .collect::<Vec<_>>();
        let buffers = snapshot
            .into_iter()
            .map(
                |(
                    view_id,
                    path,
                    dirty,
                    revision_id,
                    cursor_summary,
                    language_id,
                    active,
                    cursor,
                )| {
                    ee_mcp::OpenBufferEntry {
                        path,
                        dirty,
                        revision_id,
                        cursor_summary,
                        selection_summary: self.buffer_selection_summary(&view_id, cursor),
                        language_id,
                        active,
                    }
                },
            )
            .collect();
        serde_json::to_value(ee_mcp::OpenBuffersResult { buffers })
            .map_err(|error| AgentError::HandlerError(error.to_string()))
    }

    pub(super) fn ensure_proxy_buffer(
        &mut self,
        path: &Path,
    ) -> Result<crate::buffer::BufferId, AgentError> {
        if !path.is_absolute() {
            return Err(AgentError::invalid_params("path must be absolute"));
        }
        if let Some(id) = self.buffer_id_for_path(path) {
            return Ok(id);
        }
        if !self.path_in_read_scope(path) {
            return Err(AgentError::invalid_params(format!(
                "path outside allowed workspace: {}",
                path.display()
            )));
        }
        self.backend
            .open_buffer(Some(path.to_path_buf()))
            .map_err(|error| AgentError::Io(format!("cannot open {}: {error}", path.display())))
    }

    pub(super) fn proxy_diagnostic_entries(
        &self,
        path: Option<&Path>,
    ) -> Vec<ee_mcp::DiagnosticEntry> {
        self.backend
            .all_bufs()
            .iter()
            .filter_map(|buf| {
                let buf_path = buf.path.as_ref()?;
                if let Some(target) = path
                    && !paths_equivalent(buf_path, target)
                {
                    return None;
                }
                Some((buf_path, &buf.lines, &buf.diagnostics))
            })
            .flat_map(|(buf_path, lines, diagnostics)| {
                let starts = line_start_offsets(lines);
                diagnostics.iter().map(move |diagnostic| {
                    let (start_line, start_col) =
                        line_col_from_starts(lines, &starts, diagnostic.range.start);
                    let (end_line, end_col) =
                        line_col_from_starts(lines, &starts, diagnostic.range.end);
                    ee_mcp::DiagnosticEntry {
                        path: buf_path.display().to_string(),
                        range: ee_mcp::TextRange {
                            start_line: u32::try_from(start_line + 1).unwrap_or(u32::MAX),
                            start_character: u32::try_from(start_col + 1).unwrap_or(u32::MAX),
                            end_line: u32::try_from(end_line + 1).unwrap_or(u32::MAX),
                            end_character: u32::try_from(end_col + 1).unwrap_or(u32::MAX),
                        },
                        severity: match diagnostic.severity {
                            ee_plugin_api::model::DiagnosticSeverity::Error => {
                                String::from("error")
                            }
                            ee_plugin_api::model::DiagnosticSeverity::Warning => {
                                String::from("warning")
                            }
                            ee_plugin_api::model::DiagnosticSeverity::Information => {
                                String::from("information")
                            }
                            ee_plugin_api::model::DiagnosticSeverity::Hint => String::from("hint"),
                        },
                        source: diagnostic.source.clone(),
                        code: diagnostic.code.clone(),
                        message: diagnostic.message.clone(),
                    }
                })
            })
            .collect()
    }

    pub(super) fn proxy_get_diagnostics(
        &mut self,
        path: Option<&Path>,
    ) -> Result<serde_json::Value, AgentError> {
        if let Some(path) = path
            && self.buffer_id_for_path(path).is_none()
            && path.exists()
        {
            let _ = self.ensure_proxy_buffer(path)?;
            let _ = self.backend.drain_events();
        }
        let mut diagnostics = self.proxy_diagnostic_entries(path);
        diagnostics.sort_by(|left, right| {
            left.path
                .cmp(&right.path)
                .then(left.range.start_line.cmp(&right.range.start_line))
                .then(left.range.start_character.cmp(&right.range.start_character))
        });
        let total = u32::try_from(diagnostics.len()).unwrap_or(u32::MAX);
        let truncated = diagnostics.len() > PROXY_DIAGNOSTICS_LIMIT;
        diagnostics.truncate(PROXY_DIAGNOSTICS_LIMIT);
        serde_json::to_value(ee_mcp::DiagnosticsResult { diagnostics, truncated, total })
            .map_err(|error| AgentError::HandlerError(error.to_string()))
    }

    pub(super) fn proxy_git_repository(&self) -> Result<crate::git::GitRepository, AgentError> {
        let root =
            self.active_root_path().or_else(|| Some(self.current_workspace_root())).ok_or_else(
                || AgentError::HandlerError(String::from("active workspace root is unavailable")),
            )?;
        crate::git::GitRepository::discover(&root)
            .map_err(|error| {
                AgentError::HandlerError(format!("Git repository discovery failed: {error}"))
            })?
            .ok_or_else(|| {
                AgentError::HandlerError(String::from("active workspace is not a Git repository"))
            })
    }
}

/// Byte offset where each editor line starts (newline excluded).
fn line_start_offsets(lines: &[String]) -> Vec<usize> {
    let mut starts = Vec::with_capacity(lines.len());
    let mut offset = 0usize;
    for line in lines {
        starts.push(offset);
        offset = offset.saturating_add(line.len()).saturating_add(1);
    }
    starts
}

/// Maps a diagnostic byte offset to `(line, column)` with one binary search
/// instead of scanning every line from the start for each endpoint.
fn line_col_from_starts(lines: &[String], starts: &[usize], offset: usize) -> (usize, usize) {
    if lines.is_empty() {
        return (0, 0);
    }
    let last = lines.len() - 1;
    let line = starts.partition_point(|start| *start <= offset).saturating_sub(1).min(last);
    let col = offset.saturating_sub(starts[line]).min(lines[line].len());
    (line, col)
}
