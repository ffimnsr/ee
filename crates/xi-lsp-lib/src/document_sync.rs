use std::process;

use jsonrpc_lite::Params;
use lsp_types::*;
use serde_json::Value;

use crate::language_server_client::{LanguageServerClient, OpenDocumentState};
use crate::types::Error as LspError;
use ee_plugin_api::model::{DocumentDelta, ViewId};

impl LanguageServerClient {
    /// Send the Initialize Request given the Root URI of the
    /// Workspace. It is None for non-workspace projects.
    pub fn send_initialize<CB>(
        &mut self,
        root_uri: Option<Uri>,
        on_init: CB,
    ) -> Result<(), LspError>
    where
        CB: 'static + Send + FnOnce(&mut LanguageServerClient, Result<Value, jsonrpc_lite::Error>),
    {
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct InitializeParamsCompat {
            process_id: Option<u32>,
            #[serde(skip_serializing_if = "Option::is_none")]
            initialization_options: Option<Value>,
            capabilities: ClientCapabilities,
            #[serde(skip_serializing_if = "Option::is_none")]
            trace: Option<TraceValue>,
            #[serde(skip_serializing_if = "Option::is_none")]
            workspace_folders: Option<Vec<WorkspaceFolder>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            client_info: Option<ClientInfo>,
            #[serde(skip_serializing_if = "Option::is_none")]
            locale: Option<String>,
            #[serde(flatten)]
            work_done_progress_params: WorkDoneProgressParams,
        }

        let client_capabilities = ClientCapabilities::default();
        let workspace_folders = root_uri.clone().map(|uri| {
            let name = uri
                .as_str()
                .trim_end_matches('/')
                .rsplit('/')
                .find(|segment| !segment.is_empty())
                .unwrap_or("workspace")
                .to_string();
            vec![WorkspaceFolder { uri, name }]
        });

        let init_params = InitializeParamsCompat {
            process_id: Some(process::id()),
            initialization_options: self.initialization_options.clone(),
            capabilities: client_capabilities,
            trace: Some(TraceValue::Verbose),
            workspace_folders,
            client_info: None,
            locale: None,
            work_done_progress_params: WorkDoneProgressParams::default(),
        };

        let params = Params::from(serde_json::to_value(init_params).map_err(LspError::from)?);
        self.initialization_pending = true;
        self.try_send_request("initialize", params, Box::new(on_init)).map(|_| ())
    }

    /// Send textDocument/didOpen Notification to the Language Server
    pub fn send_did_open(
        &mut self,
        view_id: ViewId,
        document_uri: Uri,
        document_text: String,
    ) -> Result<(), LspError> {
        self.opened_documents.insert(
            view_id,
            OpenDocumentState {
                uri: document_uri.clone(),
                text: document_text.clone(),
                diagnostics: Vec::new(),
            },
        );

        if !self.is_initialized {
            return Ok(());
        }

        let text_document_did_open_params = DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                language_id: self.language_id.clone(),
                uri: document_uri,
                version: 0,
                text: document_text,
            },
        };

        let params = Params::from(
            serde_json::to_value(text_document_did_open_params).map_err(LspError::from)?,
        );
        self.send_notification("textDocument/didOpen", params)
    }

    pub fn resend_open_documents(&mut self) -> Result<(), LspError> {
        let documents = self
            .opened_documents
            .iter()
            .map(|(view_id, state)| (*view_id, state.uri.clone(), state.text.clone()))
            .collect::<Vec<_>>();

        for (view_id, uri, text) in documents {
            self.send_did_open(view_id, uri, text)?;
        }
        Ok(())
    }

    /// Send textDocument/didClose Notification to the Language Server
    pub fn send_did_close(&mut self, view_id: ViewId) -> Result<(), LspError> {
        let Some(state) = self.opened_documents.remove(&view_id) else {
            return Ok(());
        };
        if !self.is_initialized {
            return Ok(());
        }
        let text_document_did_close_params =
            DidCloseTextDocumentParams { text_document: TextDocumentIdentifier { uri: state.uri } };

        let params = Params::from(
            serde_json::to_value(text_document_did_close_params).map_err(LspError::from)?,
        );
        self.send_notification("textDocument/didClose", params)
    }

    /// Send textDocument/didChange Notification to the Language Server
    pub fn send_did_change(
        &mut self,
        view_id: ViewId,
        changes: Vec<TextDocumentContentChangeEvent>,
        version: i32,
        document_text: String,
    ) -> Result<(), LspError> {
        let Some(state) = self.opened_documents.get_mut(&view_id) else {
            return Err(LspError::Protocol(format!("missing open document for view {view_id}")));
        };
        state.text = document_text;
        let uri = state.uri.clone();
        if !self.is_initialized {
            return Ok(());
        }
        self.send_did_change_notification(uri, changes, version)
    }

    /// Send an incremental didChange while applying the delta to the cached
    /// document state without cloning the full document on every edit.
    pub fn send_did_change_delta(
        &mut self,
        view_id: ViewId,
        changes: Vec<TextDocumentContentChangeEvent>,
        version: i32,
        delta: &DocumentDelta,
    ) -> Result<(), LspError> {
        let Some(state) = self.opened_documents.get_mut(&view_id) else {
            return Err(LspError::Protocol(format!("missing open document for view {view_id}")));
        };
        if delta.apply(&mut state.text).is_none() {
            return Err(LspError::Protocol(format!(
                "incremental delta does not apply to open document for view {view_id}"
            )));
        }
        let uri = state.uri.clone();
        if !self.is_initialized {
            return Ok(());
        }
        self.send_did_change_notification(uri, changes, version)
    }

    fn send_did_change_notification(
        &mut self,
        uri: Uri,
        changes: Vec<TextDocumentContentChangeEvent>,
        version: i32,
    ) -> Result<(), LspError> {
        let text_document_did_change_params = DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier { uri, version },
            content_changes: changes,
        };
        let params = Params::from(
            serde_json::to_value(text_document_did_change_params).map_err(LspError::from)?,
        );
        self.send_notification("textDocument/didChange", params)
    }

    /// Send textDocument/didSave notification to the Language Server
    pub fn send_did_save(&mut self, view_id: ViewId) -> Result<(), LspError> {
        let Some(state) = self.opened_documents.get(&view_id) else {
            return Err(LspError::Protocol(format!("missing open document for view {view_id}")));
        };
        if !self.is_initialized {
            return Ok(());
        }
        let text_document_did_save_params = DidSaveTextDocumentParams {
            text_document: TextDocumentIdentifier { uri: state.uri.clone() },
            text: None,
        };
        let params = Params::from(
            serde_json::to_value(text_document_did_save_params).map_err(LspError::from)?,
        );
        self.send_notification("textDocument/didSave", params)
    }
}
