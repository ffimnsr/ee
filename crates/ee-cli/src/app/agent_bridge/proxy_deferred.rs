//! Deferred agent proxy tool execution.
//!
//! Proxy tools that ask xi-core/plugins for cursor/symbol data used to wait
//! synchronously on the UI thread (`thread::sleep` polls for up to 7s).  The
//! request is now queued here and advanced once per `pump_agents` tick: the
//! UI stays responsive, jobs serialize so the active view/selection stays
//! coherent, and each phase keeps its original bounded deadline.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ee_agent_host::{AgentError, ClientRequestResponse, ClientRequestResult};
use tokio::sync::oneshot;

use super::super::*;
use super::app_search::{
    PROXY_CODE_ACTIONS_LIMIT, PROXY_DOCUMENT_SYMBOLS_LIMIT, PROXY_REFERENCES_LIMIT,
    PROXY_RENAME_EDITS_LIMIT, PROXY_RENAME_FILES_LIMIT, PROXY_REVIEW_SYMBOL_FILE_LIMIT,
    PROXY_REVIEW_SYMBOLS_LIMIT,
};
use super::approval::ProxyWriteSpec;
use super::prompt::ApprovalPrompt;
use super::write::{
    AgentCodeActionPayload, AgentDocumentSymbolsPayload, AgentReferencesPayload,
    AgentRenamePayload, AgentTextEditsPayload,
};

const CURSOR_WAIT: Duration = Duration::from_secs(2);
const RESULT_WAIT: Duration = Duration::from_secs(5);
const MAX_PROXY_STEPS_PER_TICK: usize = 64;

/// One queued proxy operation.  The front of the queue owns the active view
/// transition; later jobs wait so they cannot fight over the active buffer.
pub(crate) enum PendingProxyOp {
    Request(PendingProxyRequest),
    ReviewContext(PendingReviewContext),
}

pub(crate) struct PendingProxyRequest {
    path: PathBuf,
    line: Option<u32>,
    character: Option<u32>,
    method: &'static str,
    kind: &'static str,
    params: Option<serde_json::Value>,
    payload: Option<PendingProxyPayload>,
    completion: ProxyPayloadCompletion,
}

enum ProxyPayloadPhase {
    Cursor { target_line: usize, deadline: Instant },
    Result { deadline: Instant },
}

struct PendingRenameSymbol {
    tool_path: String,
    line: u32,
    character: u32,
    new_name: String,
    route: crate::app::agents_mcp::ProxyRoute,
    reply: oneshot::Sender<ClientRequestResult>,
}

struct PendingProxyPayload {
    view_id: String,
    method: &'static str,
    kind: &'static str,
    params: Option<serde_json::Value>,
    previous_idx: usize,
    switched: bool,
    saved_selections: Option<Vec<SelectionRange>>,
    phase: ProxyPayloadPhase,
}

enum ProxyPayloadCompletion {
    DocumentSymbols {
        reply: oneshot::Sender<ClientRequestResult>,
    },
    References {
        reply: oneshot::Sender<ClientRequestResult>,
    },
    ListCodeActions {
        path: PathBuf,
        reply: oneshot::Sender<ClientRequestResult>,
    },
    PreviewRenameSymbol {
        reply: oneshot::Sender<ClientRequestResult>,
    },
    FormatFile {
        path: PathBuf,
        tool_path: String,
        route: crate::app::agents_mcp::ProxyRoute,
        reply: oneshot::Sender<ClientRequestResult>,
    },
    RenameSymbol {
        path: PathBuf,
        tool_path: String,
        line: u32,
        character: u32,
        new_name: String,
        route: crate::app::agents_mcp::ProxyRoute,
        reply: oneshot::Sender<ClientRequestResult>,
    },
}

pub(crate) struct PendingReviewContext {
    changed_files: ee_mcp::ChangedFilesResult,
    diagnostics: ee_mcp::DiagnosticsResult,
    test_suggestions: Vec<String>,
    paths: VecDeque<PathBuf>,
    nearby_symbols: Vec<ee_mcp::DocumentSymbolEntry>,
    symbols_truncated: bool,
    active: Option<PendingProxyPayload>,
    reply: oneshot::Sender<ClientRequestResult>,
}

impl App {
    pub(crate) fn enqueue_proxy_document_symbols(
        &mut self,
        path: &str,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        self.agents.pending_proxy_ops.push_back(PendingProxyOp::Request(PendingProxyRequest {
            path: PathBuf::from(path),
            line: None,
            character: None,
            method: "lsp.agent_document_symbols",
            kind: "document_symbols",
            params: Some(json!({})),
            payload: None,
            completion: ProxyPayloadCompletion::DocumentSymbols { reply },
        }));
    }

    pub(crate) fn enqueue_proxy_references(
        &mut self,
        path: &str,
        line: u32,
        character: u32,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        self.agents.pending_proxy_ops.push_back(PendingProxyOp::Request(PendingProxyRequest {
            path: PathBuf::from(path),
            line: Some(line),
            character: Some(character),
            method: "lsp.agent_references",
            kind: "references",
            params: Some(json!({})),
            payload: None,
            completion: ProxyPayloadCompletion::References { reply },
        }));
    }

    pub(crate) fn enqueue_proxy_list_code_actions(
        &mut self,
        path: &str,
        line: u32,
        character: u32,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        self.agents.pending_proxy_ops.push_back(PendingProxyOp::Request(PendingProxyRequest {
            path: PathBuf::from(path),
            line: Some(line),
            character: Some(character),
            method: "lsp.agent_code_actions",
            kind: "list_code_actions",
            params: Some(json!({})),
            payload: None,
            completion: ProxyPayloadCompletion::ListCodeActions {
                path: PathBuf::from(path),
                reply,
            },
        }));
    }

    pub(crate) fn enqueue_proxy_preview_rename_symbol(
        &mut self,
        path: &str,
        line: u32,
        character: u32,
        new_name: String,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        self.agents.pending_proxy_ops.push_back(PendingProxyOp::Request(PendingProxyRequest {
            path: PathBuf::from(path),
            line: Some(line),
            character: Some(character),
            method: "lsp.agent_rename_preview",
            kind: "preview_rename",
            params: Some(json!({ "new_name": new_name })),
            payload: None,
            completion: ProxyPayloadCompletion::PreviewRenameSymbol { reply },
        }));
    }

    pub(crate) fn enqueue_proxy_format_file(
        &mut self,
        path: &str,
        route: crate::app::agents_mcp::ProxyRoute,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        self.agents.pending_proxy_ops.push_back(PendingProxyOp::Request(PendingProxyRequest {
            path: PathBuf::from(path),
            line: None,
            character: None,
            method: "lsp.agent_format_preview",
            kind: "format_preview",
            params: Some(json!({})),
            payload: None,
            completion: ProxyPayloadCompletion::FormatFile {
                path: PathBuf::from(path),
                tool_path: path.to_string(),
                route,
                reply,
            },
        }));
    }

    pub(crate) fn enqueue_proxy_rename_symbol(
        &mut self,
        path: &str,
        line: u32,
        character: u32,
        new_name: String,
        route: crate::app::agents_mcp::ProxyRoute,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        self.agents.pending_proxy_ops.push_back(PendingProxyOp::Request(PendingProxyRequest {
            path: PathBuf::from(path),
            line: Some(line),
            character: Some(character),
            method: "lsp.agent_rename_preview",
            kind: "preview_rename",
            params: Some(json!({ "new_name": new_name })),
            payload: None,
            completion: ProxyPayloadCompletion::RenameSymbol {
                path: PathBuf::from(path),
                tool_path: path.to_string(),
                line,
                character,
                new_name,
                route,
                reply,
            },
        }));
    }

    pub(crate) fn enqueue_proxy_review_context(
        &mut self,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        match self.prepare_review_context_job(reply) {
            Ok(Some(job)) => {
                self.agents.pending_proxy_ops.push_back(PendingProxyOp::ReviewContext(job));
            }
            Ok(None) => {}
            Err((error, reply)) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    fn prepare_review_context_job(
        &mut self,
        reply: oneshot::Sender<ClientRequestResult>,
    ) -> Result<Option<PendingReviewContext>, (AgentError, oneshot::Sender<ClientRequestResult>)>
    {
        let (changed_files, diagnostics, test_suggestions) = match self.proxy_review_context_base()
        {
            Ok(value) => value,
            Err(error) => return Err((error, reply)),
        };
        let symbols_truncated = changed_files.files.len() > PROXY_REVIEW_SYMBOL_FILE_LIMIT;
        let paths = changed_files
            .files
            .iter()
            .take(PROXY_REVIEW_SYMBOL_FILE_LIMIT)
            .filter_map(|entry| {
                let path = PathBuf::from(&entry.path);
                if self.buffer_id_for_path(&path).is_some() { Some(path) } else { None }
            })
            .collect::<VecDeque<_>>();
        Ok(Some(PendingReviewContext {
            changed_files,
            diagnostics,
            test_suggestions,
            paths,
            nearby_symbols: Vec::new(),
            symbols_truncated,
            active: None,
            reply,
        }))
    }

    /// Advances queued proxy operations without blocking.  Called once per
    /// `pump_agents` tick; each op yields between cursor/result phases.
    pub(crate) fn pump_pending_proxy_ops(&mut self) {
        for _ in 0..MAX_PROXY_STEPS_PER_TICK {
            let Some(op) = self.agents.pending_proxy_ops.pop_front() else {
                break;
            };
            let pending = match op {
                PendingProxyOp::Request(request) => {
                    self.poll_proxy_request(request).map(PendingProxyOp::Request)
                }
                PendingProxyOp::ReviewContext(review) => {
                    self.poll_proxy_review(review).map(PendingProxyOp::ReviewContext)
                }
            };
            if let Some(op) = pending {
                self.agents.pending_proxy_ops.push_front(op);
                break;
            }
        }
    }

    fn poll_proxy_request(
        &mut self,
        mut request: PendingProxyRequest,
    ) -> Option<PendingProxyRequest> {
        if request.payload.is_none() {
            let params = request.params.take().expect("queued proxy params present");
            match self.begin_proxy_payload(
                &request.path,
                request.line,
                request.character,
                request.method,
                request.kind,
                params,
            ) {
                Ok(payload) => request.payload = Some(payload),
                Err(error) => {
                    self.complete_proxy_payload(request.completion, Err(error));
                    return None;
                }
            }
        }
        let payload = request.payload.as_mut().expect("proxy payload started");
        match self.poll_proxy_payload(payload) {
            Ok(None) => Some(request),
            Ok(Some(value)) => {
                let payload = request.payload.take().expect("proxy payload present");
                self.restore_proxy_payload_state(&payload);
                let result = match value.get("error").and_then(serde_json::Value::as_str) {
                    Some(message) => Err(AgentError::HandlerError(message.to_owned())),
                    None => Ok(value),
                };
                self.complete_proxy_payload(request.completion, result);
                None
            }
            Err(error) => {
                let payload = request.payload.take().expect("proxy payload present");
                self.restore_proxy_payload_state(&payload);
                self.complete_proxy_payload(request.completion, Err(error));
                None
            }
        }
    }

    fn poll_proxy_review(
        &mut self,
        mut review: PendingReviewContext,
    ) -> Option<PendingReviewContext> {
        loop {
            if let Some(payload) = review.active.as_mut() {
                match self.poll_proxy_payload(payload) {
                    Ok(None) => return Some(review),
                    Ok(Some(value)) => {
                        let payload = review.active.take().expect("review payload present");
                        self.restore_proxy_payload_state(&payload);
                        self.accept_review_symbol_payload(&mut review, value);
                    }
                    Err(_) => {
                        let payload = review.active.take().expect("review payload present");
                        self.restore_proxy_payload_state(&payload);
                    }
                }
            }
            while let Some(path) = review.paths.pop_front() {
                match self.begin_proxy_payload(
                    &path,
                    None,
                    None,
                    "lsp.agent_document_symbols",
                    "document_symbols",
                    json!({}),
                ) {
                    Ok(payload) => {
                        review.active = Some(payload);
                        break;
                    }
                    Err(_) => continue,
                }
            }
            if review.active.is_none() {
                self.complete_review_context(review);
                return None;
            }
        }
    }

    fn accept_review_symbol_payload(
        &mut self,
        review: &mut PendingReviewContext,
        value: serde_json::Value,
    ) {
        let Ok(payload) = serde_json::from_value::<AgentDocumentSymbolsPayload>(value) else {
            return;
        };
        let mut symbols = payload.symbols;
        if symbols.len() > PROXY_DOCUMENT_SYMBOLS_LIMIT {
            review.symbols_truncated = true;
        }
        symbols.truncate(PROXY_DOCUMENT_SYMBOLS_LIMIT);
        let remaining = PROXY_REVIEW_SYMBOLS_LIMIT.saturating_sub(review.nearby_symbols.len());
        review.nearby_symbols.extend(symbols.into_iter().take(remaining));
    }

    fn complete_review_context(&mut self, review: PendingReviewContext) {
        let result = serde_json::to_value(ee_mcp::ReviewContextResult {
            changed_files: review.changed_files,
            diagnostics: review.diagnostics,
            nearby_symbols: review.nearby_symbols,
            symbols_truncated: review.symbols_truncated,
            test_suggestions: review.test_suggestions,
        })
        .map_err(|error| AgentError::HandlerError(error.to_string()));
        let _ = review.reply.send(result.map(ClientRequestResponse::ProxyValue));
    }

    fn begin_proxy_payload(
        &mut self,
        path: &Path,
        line: Option<u32>,
        character: Option<u32>,
        method: &'static str,
        kind: &'static str,
        params: serde_json::Value,
    ) -> Result<PendingProxyPayload, AgentError> {
        let buf_id = self.ensure_proxy_buffer(path)?;
        let previous_idx = self.backend.current_idx();
        let switched = self.backend.active().id != buf_id;
        if switched {
            self.backend.switch_to_id(buf_id).map_err(|error| {
                AgentError::Io(format!("cannot switch to {}: {error}", path.display()))
            })?;
        }
        let saved_selections =
            if !switched { self.backend.selections_preview().ok() } else { None };
        let view_id = self.backend.active().view_id.clone();
        let mut payload = PendingProxyPayload {
            view_id,
            method,
            kind,
            params: Some(params),
            previous_idx,
            switched,
            saved_selections,
            phase: ProxyPayloadPhase::Result { deadline: Instant::now() },
        };
        match line {
            Some(line) => {
                let character = character.unwrap_or(1);
                self.move_cursor_to(
                    (line.saturating_sub(1)) as usize,
                    (character.saturating_sub(1)) as usize,
                );
                payload.phase = ProxyPayloadPhase::Cursor {
                    target_line: (line.saturating_sub(1)) as usize,
                    deadline: Instant::now() + CURSOR_WAIT,
                };
            }
            None => {
                let params = payload.params.take().expect("params present");
                if let Err(error) = self
                    .backend
                    .send_plugin_command_for_view(method, params, &payload.view_id)
                    .map_err(|error| AgentError::Io(format!("{method} failed: {error}")))
                {
                    self.restore_proxy_payload_state(&payload);
                    return Err(error);
                }
                payload.phase =
                    ProxyPayloadPhase::Result { deadline: Instant::now() + RESULT_WAIT };
            }
        }
        Ok(payload)
    }

    fn poll_proxy_payload(
        &mut self,
        payload: &mut PendingProxyPayload,
    ) -> Result<Option<serde_json::Value>, AgentError> {
        loop {
            match &payload.phase {
                ProxyPayloadPhase::Cursor { target_line, deadline } => {
                    self.backend
                        .drain_events()
                        .map_err(|error| AgentError::Io(format!("drain failed: {error}")))?;
                    if self.backend.cursor_line == *target_line || Instant::now() >= *deadline {
                        let params = payload.params.take().expect("cursor params present");
                        self.backend
                            .send_plugin_command_for_view(payload.method, params, &payload.view_id)
                            .map_err(|error| {
                                AgentError::Io(format!("{} failed: {error}", payload.method))
                            })?;
                        payload.phase =
                            ProxyPayloadPhase::Result { deadline: Instant::now() + RESULT_WAIT };
                    } else {
                        return Ok(None);
                    }
                }
                ProxyPayloadPhase::Result { deadline } => {
                    let deadline = *deadline;
                    self.backend
                        .drain_events()
                        .map_err(|error| AgentError::Io(format!("drain failed: {error}")))?;
                    let pending = self.backend.drain_pending_agent_tool_results();
                    let mut remainder = Vec::new();
                    let mut matched = None;
                    for entry in pending {
                        if matched.is_none()
                            && entry.0 == payload.view_id
                            && entry.1 == payload.kind
                        {
                            matched = Some(entry.2);
                        } else {
                            remainder.push(entry);
                        }
                    }
                    self.backend.pending_agent_tool_results.extend(remainder);
                    if let Some(value) = matched {
                        return Ok(Some(value));
                    }
                    if Instant::now() >= deadline {
                        return Err(AgentError::Io(format!("{} timed out", payload.method)));
                    }
                    return Ok(None);
                }
            }
        }
    }

    fn restore_proxy_payload_state(&mut self, payload: &PendingProxyPayload) {
        if !payload.switched {
            if let Some(selections) = &payload.saved_selections {
                let _ = self.backend.set_selections(selections);
            }
        } else if self.backend.current_idx() != payload.previous_idx {
            self.backend.switch_to_idx(payload.previous_idx);
        }
    }

    fn complete_proxy_payload(
        &mut self,
        completion: ProxyPayloadCompletion,
        payload: Result<serde_json::Value, AgentError>,
    ) {
        match completion {
            ProxyPayloadCompletion::DocumentSymbols { reply } => {
                let value = payload.and_then(|value| {
                    let mut symbols = serde_json::from_value::<AgentDocumentSymbolsPayload>(value)
                        .map_err(|error| AgentError::HandlerError(error.to_string()))?
                        .symbols;
                    let total = u32::try_from(symbols.len()).unwrap_or(u32::MAX);
                    let truncated = symbols.len() > PROXY_DOCUMENT_SYMBOLS_LIMIT;
                    symbols.truncate(PROXY_DOCUMENT_SYMBOLS_LIMIT);
                    serde_json::to_value(ee_mcp::DocumentSymbolsResult {
                        symbols,
                        truncated,
                        total,
                    })
                    .map_err(|error| AgentError::HandlerError(error.to_string()))
                });
                reply_proxy_value(reply, value);
            }
            ProxyPayloadCompletion::References { reply } => {
                let value = payload.and_then(|value| {
                    let mut references = serde_json::from_value::<AgentReferencesPayload>(value)
                        .map_err(|error| AgentError::HandlerError(error.to_string()))?
                        .references;
                    let total = u32::try_from(references.len()).unwrap_or(u32::MAX);
                    let truncated = references.len() > PROXY_REFERENCES_LIMIT;
                    references.truncate(PROXY_REFERENCES_LIMIT);
                    serde_json::to_value(ee_mcp::ReferencesResult { references, truncated, total })
                        .map_err(|error| AgentError::HandlerError(error.to_string()))
                });
                reply_proxy_value(reply, value);
            }
            ProxyPayloadCompletion::ListCodeActions { path, reply } => {
                let value = payload.and_then(|value| {
                    let actions = serde_json::from_value::<AgentCodeActionPayload>(value)
                        .map_err(|error| AgentError::HandlerError(error.to_string()))?
                        .actions;
                    let total = u32::try_from(actions.len()).unwrap_or(u32::MAX);
                    let truncated = actions.len() > PROXY_CODE_ACTIONS_LIMIT;
                    let path_text = path.display().to_string();
                    let mut listed = Vec::new();
                    for action in actions.into_iter().take(PROXY_CODE_ACTIONS_LIMIT) {
                        let action_id =
                            format!("proxy-action-{}", self.agents.mcp.next_proxy_action_id);
                        self.agents.mcp.next_proxy_action_id =
                            self.agents.mcp.next_proxy_action_id.saturating_add(1);
                        self.agents.mcp.proxy_code_actions.insert(
                            action_id.clone(),
                            crate::app::agents_mcp::CachedProxyCodeAction {
                                path: path_text.clone(),
                                has_command: action.has_command,
                                edits: action.edits,
                            },
                        );
                        listed.push(ee_mcp::CodeActionEntry {
                            action_id,
                            title: action.title,
                            kind: action.kind,
                        });
                    }
                    serde_json::to_value(ee_mcp::CodeActionsResult {
                        actions: listed,
                        truncated,
                        total,
                    })
                    .map_err(|error| AgentError::HandlerError(error.to_string()))
                });
                reply_proxy_value(reply, value);
            }
            ProxyPayloadCompletion::PreviewRenameSymbol { reply } => {
                let value = payload.and_then(|value| self.finish_rename_preview(value));
                reply_proxy_value(reply, value);
            }
            ProxyPayloadCompletion::FormatFile { path, tool_path, route, reply } => {
                self.finish_proxy_format_file(payload, path, tool_path, route, reply);
            }
            ProxyPayloadCompletion::RenameSymbol {
                path: _,
                tool_path,
                line,
                character,
                new_name,
                route,
                reply,
            } => {
                self.finish_proxy_rename_symbol(
                    payload,
                    PendingRenameSymbol { tool_path, line, character, new_name, route, reply },
                );
            }
        }
    }

    fn finish_proxy_format_file(
        &mut self,
        payload: Result<serde_json::Value, AgentError>,
        path: PathBuf,
        tool_path: String,
        route: crate::app::agents_mcp::ProxyRoute,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let payload = match payload {
            Ok(value) => value,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let payload = match serde_json::from_value::<AgentTextEditsPayload>(payload) {
            Ok(payload) => payload,
            Err(error) => {
                let _ = reply.send(Err(AgentError::HandlerError(error.to_string())));
                return;
            }
        };
        if payload.edits.is_empty() {
            let result = self.current_proxy_edit_result(&path, 0);
            let _ = reply.send(result.map(|value| ClientRequestResponse::ProxyValue(json!(value))));
            return;
        }
        let prepared = match self.prepare_planned_file_write(&path, &payload.edits) {
            Ok(prepared) => prepared,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let detail = format!(
            "{} ({} bytes, {} edit{})",
            path.display(),
            prepared.content.len(),
            prepared.proxy_edit_count,
            if prepared.proxy_edit_count == 1 { "" } else { "s" }
        );
        let spec = ProxyWriteSpec { title: String::from("ee_format_file"), detail, prepared };
        let mcp =
            self.mcp_invocation_for_tool("ee_format_file", json!({ "path": tool_path }), route);
        self.request_bridge_approval(ApprovalPrompt::proxy_write(spec, mcp, true, reply));
    }

    fn finish_proxy_rename_symbol(
        &mut self,
        payload: Result<serde_json::Value, AgentError>,
        request: PendingRenameSymbol,
    ) {
        let PendingRenameSymbol { tool_path, line, character, new_name, route, reply } = request;
        let payload = match payload {
            Ok(value) => value,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let payload = match serde_json::from_value::<AgentRenamePayload>(payload) {
            Ok(payload) => payload,
            Err(error) => {
                let _ = reply.send(Err(AgentError::HandlerError(error.to_string())));
                return;
            }
        };
        let mut writes = Vec::new();
        let mut total_edits = 0u32;
        for file in payload.files {
            let file_path = PathBuf::from(&file.path);
            if let Err(error) = self.validate_workspace_write_path(&file_path) {
                let _ = reply.send(Err(error));
                return;
            }
            match self.prepare_planned_file_write(&file_path, &file.edits) {
                Ok(prepared) => {
                    total_edits = total_edits.saturating_add(prepared.proxy_edit_count);
                    writes.push(prepared);
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                    return;
                }
            }
        }
        if writes.is_empty() {
            let _ = reply.send(Ok(ClientRequestResponse::ProxyValue(json!(
                ee_mcp::WorkspaceEditResult { files: Vec::new(), file_count: 0, edit_count: 0 }
            ))));
            return;
        }
        let detail = format!(
            "{} file{}, {} edit{}",
            writes.len(),
            if writes.len() == 1 { "" } else { "s" },
            total_edits,
            if total_edits == 1 { "" } else { "s" }
        );
        let mcp = self.mcp_invocation_for_tool(
            "ee_rename_symbol",
            json!({
                "character": character,
                "line": line,
                "new_name": new_name,
                "path": tool_path
            }),
            route,
        );
        self.request_bridge_approval(ApprovalPrompt::proxy_write_batch(
            String::from("ee_rename_symbol"),
            detail,
            writes,
            total_edits,
            mcp,
            true,
            reply,
        ));
    }

    fn finish_rename_preview(
        &mut self,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AgentError> {
        let mut files = serde_json::from_value::<AgentRenamePayload>(value)
            .map_err(|error| AgentError::HandlerError(error.to_string()))?
            .files;
        for file in &files {
            self.validate_workspace_write_path(Path::new(&file.path))?;
        }
        let total_files = u32::try_from(files.len()).unwrap_or(u32::MAX);
        let total_edits = u32::try_from(files.iter().map(|file| file.edits.len()).sum::<usize>())
            .unwrap_or(u32::MAX);
        let mut seen_edits = 0usize;
        let mut truncated = files.len() > PROXY_RENAME_FILES_LIMIT;
        files.truncate(PROXY_RENAME_FILES_LIMIT);
        for file in &mut files {
            if seen_edits >= PROXY_RENAME_EDITS_LIMIT {
                file.edits.clear();
                truncated = true;
                continue;
            }
            let remaining = PROXY_RENAME_EDITS_LIMIT.saturating_sub(seen_edits);
            if file.edits.len() > remaining {
                file.edits.truncate(remaining);
                truncated = true;
            }
            seen_edits = seen_edits.saturating_add(file.edits.len());
        }
        serde_json::to_value(ee_mcp::RenamePreviewResult {
            files,
            truncated,
            total_files,
            total_edits,
        })
        .map_err(|error| AgentError::HandlerError(error.to_string()))
    }
}

fn reply_proxy_value(
    reply: oneshot::Sender<ClientRequestResult>,
    value: Result<serde_json::Value, AgentError>,
) {
    let _ = reply.send(value.map(ClientRequestResponse::ProxyValue));
}
