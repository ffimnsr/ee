// Copyright 2018 The xi-editor Authors.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, BufWriter};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ee_plugin_api::error::PluginError;
use ee_plugin_api::model::{DeltaOp, DocumentDelta, EditAck, TextEdit as CoreTextEdit};
use log::error;
use lsp_server::Message as LspServerMessage;
use url::Url;
#[cfg(test)]
use xi_rope::rope::{RopeDelta, count_utf16_code_units};

use crate::conversion_utils::*;
use crate::language_server_client::LanguageServerClient;
use crate::lsp_plugin::{HostUi, PluginView};
use crate::result_queue::ResultQueue;
use crate::types::Error;

const MAX_LSP_BODY_BYTES: usize = 16 * 1024 * 1024;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);
use lsp_types::Uri;
use lsp_types::*;

#[derive(Debug, Clone, Default)]
pub struct ServerStartOptions {
    pub file_extensions: Vec<String>,
    pub env_overrides: BTreeMap<String, String>,
    pub initialization_options: Option<serde_json::Value>,
}

fn stderr_is_user_visible(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("panic")
        || lower.contains("panicked")
        || lower.contains("error")
        || lower.contains("failed")
}

#[doc(hidden)]
pub fn read_transport_message<R: BufRead>(
    reader: &mut R,
) -> Result<Option<LspServerMessage>, Error> {
    let Some(message) = lsp_server::Message::read(reader)? else {
        return Ok(None);
    };

    let message_bytes = serde_json::to_vec(&message)?;
    if message_bytes.len() > MAX_LSP_BODY_BYTES {
        return Err(Error::Protocol(format!(
            "LSP message too large ({} bytes)",
            message_bytes.len()
        )));
    }

    Ok(Some(message))
}

pub fn file_path_to_uri(path: &Path) -> Result<Uri, Error> {
    let absolute_path;
    let path = if path.is_absolute() {
        path
    } else {
        absolute_path = env::current_dir().map_err(|_| Error::PathError)?.join(path);
        absolute_path.as_path()
    };

    Url::from_file_path(path)
        .map_err(|_| Error::FileUrlParseError)?
        .as_str()
        .parse()
        .map_err(|_| Error::FileUrlParseError)
}

/// Get contents changes of a document modeled according to Language Server Protocol
/// given the RopeDelta
#[cfg(test)]
fn position_of_offset_in_document(text: &str, offset: usize) -> Result<Position, PluginError> {
    if offset > text.len() || !text.is_char_boundary(offset) {
        return Err(PluginError::Schema { message: String::from("bad request offset") });
    }

    let prefix = text
        .get(..offset)
        .ok_or(PluginError::Schema { message: String::from("bad request offset") })?;
    let line = prefix.bytes().filter(|byte| *byte == b'\n').count();
    let line_start = prefix.rfind('\n').map(|idx| idx + 1).unwrap_or(0);
    let character = count_utf16_code_units(
        text.get(line_start..offset)
            .ok_or(PluginError::Schema { message: String::from("bad request offset") })?,
    );

    Ok(Position {
        line: u32::try_from(line)
            .map_err(|_| PluginError::Schema { message: String::from("bad request offset") })?,
        character: u32::try_from(character)
            .map_err(|_| PluginError::Schema { message: String::from("bad request offset") })?,
    })
}

#[cfg(test)]
fn document_content_changes_from_delta<FP>(
    delta: Option<&RopeDelta>,
    mut position_of_offset: FP,
    document_text: &str,
) -> Result<Vec<TextDocumentContentChangeEvent>, PluginError>
where
    FP: FnMut(usize) -> Result<Position, PluginError>,
{
    if let Some(delta) = delta {
        let (interval, _) = delta.summary();
        let (start, end) = interval.start_end();

        if let Some(node) = delta.as_simple_insert() {
            let text = String::from(node);

            return Ok(vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: position_of_offset(start)?,
                    end: position_of_offset(end)?,
                }),
                range_length: None,
                text,
            }]);
        } else if delta.is_simple_delete() {
            let mut end_position = position_of_offset(end)?;

            if end_position.character == 0 {
                let mut ep = position_of_offset(end - 1)?;
                ep.character += 1;
                end_position = ep;
            }

            return Ok(vec![TextDocumentContentChangeEvent {
                range: Some(Range { start: position_of_offset(start)?, end: end_position }),
                range_length: None,
                text: String::new(),
            }]);
        }
    }

    Ok(vec![TextDocumentContentChangeEvent {
        range: None,
        range_length: None,
        text: document_text.to_string(),
    }])
}

/// Build incremental content changes for a simple insert/delete delta.
///
/// `view` must still hold the pre-edit document cache: LSP incremental ranges
/// refer to the document before the change. Returns `Ok(None)` when the delta
/// is not a single insert/delete and the caller must fall back to full text.
pub(crate) fn incremental_changes_for_delta(
    view: &PluginView,
    delta: &DocumentDelta,
) -> Result<Option<Vec<TextDocumentContentChangeEvent>>, PluginError> {
    if delta.ops.len() != 1 {
        return Ok(None);
    }
    match &delta.ops[0] {
        DeltaOp::Insert { offset, text } => {
            let position = get_position_of_offset(view, *offset)?;
            Ok(Some(vec![TextDocumentContentChangeEvent {
                range: Some(Range::new(position, position)),
                range_length: None,
                text: text.clone(),
            }]))
        }
        DeltaOp::Delete { start, end } => {
            let start_position = get_position_of_offset(view, *start)?;
            let end_position = get_position_of_offset(view, *end)?;
            Ok(Some(vec![TextDocumentContentChangeEvent {
                range: Some(Range::new(start_position, end_position)),
                range_length: None,
                text: String::new(),
            }]))
        }
    }
}

pub(crate) fn model_edits_from_lsp_text_edits(
    view: &PluginView,
    edits: &[TextEdit],
) -> Result<Vec<CoreTextEdit>, Error> {
    let document_text = view
        .get_document()
        .map_err(|err| Error::Protocol(format!("document fetch failed: {err:?}")))?;
    let line_index = TextLineIndex::new(&document_text);
    let mut resolved_edits = edits
        .iter()
        .map(|edit| {
            let start = line_index
                .offset_of_position(edit.range.start, false)
                .map_err(|err| Error::Protocol(format!("invalid edit start: {err:?}")))?;
            let end = line_index
                .offset_of_position(edit.range.end, false)
                .map_err(|err| Error::Protocol(format!("invalid edit end: {err:?}")))?;
            Ok((start, end, edit.new_text.clone()))
        })
        .collect::<Result<Vec<_>, Error>>()?;

    resolved_edits.sort_by_key(|(start, end, _)| (*start, *end));
    let mut model_edits = Vec::new();
    let mut last_end = 0usize;

    for (start, end, new_text) in resolved_edits {
        if start < last_end {
            return Err(Error::Protocol(String::from("overlapping text edits are not supported")));
        }
        model_edits
            .push(CoreTextEdit { range: ee_plugin_api::model::Range { start, end }, new_text });
        last_end = end;
    }

    Ok(model_edits)
}

pub(crate) fn apply_lsp_text_edits(
    view: &PluginView,
    edits: &[TextEdit],
    author: &str,
) -> Result<EditAck, Error> {
    let edits = model_edits_from_lsp_text_edits(view, edits)?;
    view.apply_text_edits(&edits, author)
        .map_err(|err| Error::Protocol(format!("failed to apply plugin edit: {err:?}")))
}

fn spawn_stdout_thread(
    language_id: &str,
    stdout: std::process::ChildStdout,
    ls_client: Arc<Mutex<LanguageServerClient>>,
) -> Result<(), Error> {
    let thread_name = format!("{}-lsp-stdout-looper", language_id);
    let language_id = language_id.to_owned();
    thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_transport_message(&mut reader) {
                    Ok(Some(msg)) => {
                        let Ok(mut server_locked) = ls_client.lock() else {
                            error!("language server {} client lock poisoned", language_id);
                            break;
                        };
                        server_locked.handle_lsp_message(msg);
                    }
                    Ok(None) => {
                        let Ok(mut server_locked) = ls_client.lock() else {
                            error!("language server {} client lock poisoned", language_id);
                            break;
                        };
                        server_locked.initialization_pending = false;
                        server_locked.is_initialized = false;
                        server_locked.server_capabilities = None;
                        server_locked.fail_pending_requests("language server stdout closed");
                        server_locked.record_server_failure("language server stdout closed");
                        break;
                    }
                    Err(err) => {
                        let Ok(mut server_locked) = ls_client.lock() else {
                            error!("language server {} client lock poisoned", language_id);
                            break;
                        };
                        server_locked.initialization_pending = false;
                        server_locked.is_initialized = false;
                        server_locked.server_capabilities = None;
                        server_locked.fail_pending_requests("language server read failed");
                        server_locked
                            .record_server_failure(format!("language server read failed: {err}"));
                        break;
                    }
                }
            }
        })
        .map(|_| ())
        .map_err(|err| Error::ServerStart {
            context: "stdout thread spawn",
            message: err.to_string(),
        })
}

fn spawn_stderr_thread(
    language_id: &str,
    stderr: std::process::ChildStderr,
    ls_client: Arc<Mutex<LanguageServerClient>>,
) -> Result<(), Error> {
    let thread_name = format!("{}-lsp-stderr-looper", language_id);
    let language_id = language_id.to_owned();
    thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines() {
                match line {
                    Ok(line) if line.trim().is_empty() => (),
                    Ok(line) => {
                        error!("language server {} stderr: {}", language_id, line);
                        if stderr_is_user_visible(&line) {
                            let Ok(mut server_locked) = ls_client.lock() else {
                                error!("language server {} client lock poisoned", language_id);
                                break;
                            };
                            server_locked.record_server_failure(line);
                        }
                    }
                    Err(err) => {
                        error!("language server {} stderr read failed: {:?}", language_id, err);
                        break;
                    }
                }
            }
        })
        .map(|_| ())
        .map_err(|err| Error::ServerStart {
            context: "stderr thread spawn",
            message: err.to_string(),
        })
}

pub fn shutdown_language_server(ls_client: &Arc<Mutex<LanguageServerClient>>) -> Result<(), Error> {
    let process = {
        let mut client =
            ls_client.lock().map_err(|_| Error::LockPoisoned("language server client"))?;
        let _ = client.try_send_request(
            "shutdown",
            jsonrpc_lite::Params::None(()),
            Box::new(|client: &mut LanguageServerClient, result| {
                if let Err(err) = result {
                    client.record_server_failure(format!("shutdown request failed: {err:?}"));
                }
            }),
        );
        let _ = client.send_notification("exit", jsonrpc_lite::Params::None(()));
        client.process_handle()
    };

    // Wait for the process itself rather than burning a separate response
    // timeout first: a server that exits on "exit" finishes immediately, and a
    // hung server is still killed at the single shutdown deadline.
    let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
    loop {
        let mut process_guard =
            process.lock().map_err(|_| Error::LockPoisoned("language server process"))?;
        match process_guard.try_wait()? {
            Some(_) => return Ok(()),
            None if Instant::now() >= deadline => {
                process_guard.kill()?;
                let _ = process_guard.wait();
                return Ok(());
            }
            None => drop(process_guard),
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// Get workspace root using the Workspace Identifier and the opened document path
/// For example: Cargo.toml can be used to identify a Rust Workspace
/// This method traverses up to file tree to return the path to the Workspace root folder
pub fn get_workspace_root_uri(
    workspace_identifier: &str,
    document_path: &Path,
) -> Result<Uri, Error> {
    let identifier_os_str = OsStr::new(&workspace_identifier);

    let mut current_path = document_path;
    loop {
        let parent_path = current_path.parent();
        if let Some(path) = parent_path {
            for entry in (path.read_dir()?).flatten() {
                if entry.file_name() == identifier_os_str {
                    return file_path_to_uri(path);
                };
            }
            current_path = path;
        } else {
            break Err(Error::PathError);
        }
    }
}

/// Start a new Language Server Process by spawning a process given the parameters
/// Returns a Arc to the Language Server Client which abstracts connection to the
/// server
pub fn start_new_server(
    command: String,
    arguments: Vec<String>,
    language_id: &str,
    core: HostUi,
    result_queue: ResultQueue,
    options: ServerStartOptions,
) -> Result<Arc<Mutex<LanguageServerClient>>, Error> {
    let mut process_builder = Command::new(command);
    configure_language_server_env(&mut process_builder, &options.env_overrides);
    let mut process = process_builder
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| Error::ServerStart { context: "process spawn", message: err.to_string() })?;

    let stdin = process.stdin.take().ok_or_else(|| Error::ServerStart {
        context: "stdin capture",
        message: String::from("missing child stdin"),
    })?;
    let stdout = process.stdout.take().ok_or_else(|| Error::ServerStart {
        context: "stdout capture",
        message: String::from("missing child stdout"),
    })?;
    let stderr = process.stderr.take().ok_or_else(|| Error::ServerStart {
        context: "stderr capture",
        message: String::from("missing child stderr"),
    })?;

    let process = Arc::new(Mutex::new(process));
    let writer = Box::new(BufWriter::new(stdin));

    let language_server_client = Arc::new(Mutex::new(LanguageServerClient::new(
        writer,
        Arc::clone(&process),
        core,
        result_queue,
        language_id.to_owned(),
        options.file_extensions,
        options.initialization_options,
    )));

    spawn_stdout_thread(language_id, stdout, Arc::clone(&language_server_client))?;
    spawn_stderr_thread(language_id, stderr, Arc::clone(&language_server_client))?;

    Ok(language_server_client)
}

fn configure_language_server_env(
    process_builder: &mut Command,
    env_overrides: &BTreeMap<String, String>,
) {
    process_builder.env_clear();
    for (key, value) in env::vars_os() {
        if should_inherit_language_server_env_var(key.as_os_str()) {
            process_builder.env(&key, &value);
        }
    }
    for (key, value) in env_overrides {
        process_builder.env(key, value);
    }
}

fn should_inherit_language_server_env_var(key: &OsStr) -> bool {
    #[cfg(windows)]
    const ALLOWED: &[&str] = &[
        "COMSPEC",
        "HOMEDRIVE",
        "HOMEPATH",
        "LOCALAPPDATA",
        "PATH",
        "PATHEXT",
        "SYSTEMDRIVE",
        "SYSTEMROOT",
        "TEMP",
        "TMP",
        "USERPROFILE",
    ];
    #[cfg(not(windows))]
    const ALLOWED: &[&str] = &[
        "HOME",
        "LANG",
        "LC_ALL",
        "LC_COLLATE",
        "LC_CTYPE",
        "LC_MESSAGES",
        "LC_NUMERIC",
        "LC_TIME",
        "LOGNAME",
        "PATH",
        "SHELL",
        "TMPDIR",
        "USER",
    ];

    key.to_str().is_some_and(|key| ALLOWED.contains(&key))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::thread;

    use ee_plugin_api::context::ServiceCaller;
    use xi_rope::{DeltaBuilder, Interval, Rope};

    use crate::lsp_plugin::host_ui::HostUi;
    use serde_json::{Value, json};

    use super::*;

    struct CaptureCaller;

    impl ee_plugin_api::context::ServiceCaller for CaptureCaller {
        fn call_service(
            &self,
            _service: ee_plugin_api::ids::ServiceId,
            _method: &str,
            _params: Value,
        ) -> Result<Value, ee_plugin_api::error::PluginError> {
            Ok(Value::Null)
        }

        fn submit_effects(
            &self,
            _effects: Vec<ee_plugin_api::effect::Effect>,
        ) -> Result<(), ee_plugin_api::error::PluginError> {
            Ok(())
        }
    }

    fn test_core_proxy() -> HostUi {
        HostUi::new(Arc::new(CaptureCaller))
    }

    struct DocumentCaller {
        text: &'static str,
    }

    impl ServiceCaller for DocumentCaller {
        fn call_service(
            &self,
            service: ee_plugin_api::ids::ServiceId,
            method: &str,
            _params: Value,
        ) -> Result<Value, PluginError> {
            Ok(match (service.as_str(), method) {
                ("editor.views@1", "view_buffer") => json!(7),
                ("editor.document@1", "snapshot") => json!({
                    "buffer_id": 7,
                    "rev": 1,
                    "len": self.text.len(),
                    "line_count": self.text.split('\n').count(),
                    "path": "/tmp/test.rs",
                    "language": "rust",
                    "vlf": false,
                }),
                ("editor.document@1", "document_text") => json!(self.text),
                ("editor.selection@1", "get") => json!([]),
                _ => Value::Null,
            })
        }

        fn submit_effects(
            &self,
            _effects: Vec<ee_plugin_api::effect::Effect>,
        ) -> Result<(), ee_plugin_api::error::PluginError> {
            Ok(())
        }
    }

    fn document_view(text: &'static str) -> PluginView {
        let caller: Arc<dyn ServiceCaller> = Arc::new(DocumentCaller { text });
        PluginView::load(caller, ee_plugin_api::model::ViewId(7)).expect("test view should load")
    }

    #[test]
    fn incremental_changes_for_delta_use_pre_edit_positions() {
        let view = document_view("alpha\nbeta");

        let insert = incremental_changes_for_delta(
            &view,
            &DocumentDelta { ops: vec![DeltaOp::Insert { offset: 7, text: String::from("X") }] },
        )
        .expect("insert changes should build")
        .expect("single insert should be incremental");
        assert_eq!(insert.len(), 1);
        assert_eq!(insert[0].range, Some(Range::new(Position::new(1, 1), Position::new(1, 1))));
        assert_eq!(insert[0].text, "X");

        let delete = incremental_changes_for_delta(
            &view,
            &DocumentDelta { ops: vec![DeltaOp::Delete { start: 5, end: 6 }] },
        )
        .expect("delete changes should build")
        .expect("single delete should be incremental");
        assert_eq!(delete.len(), 1);
        assert_eq!(delete[0].range, Some(Range::new(Position::new(0, 5), Position::new(1, 0))));
        assert_eq!(delete[0].text, "");
    }

    #[test]
    fn incremental_changes_for_delta_falls_back_for_multi_op_deltas() {
        let view = document_view("alpha\nbeta");
        let changes = incremental_changes_for_delta(
            &view,
            &DocumentDelta {
                ops: vec![
                    DeltaOp::Insert { offset: 0, text: String::from("!") },
                    DeltaOp::Delete { start: 1, end: 2 },
                ],
            },
        )
        .expect("multi-op delta should not fail");

        assert!(changes.is_none());
    }

    #[test]
    fn start_new_server_records_visible_stderr() {
        let client = start_new_server(
            String::from("sh"),
            vec![
                String::from("-c"),
                // Emit diagnostics, then exit once shutdown writes the LSP
                // request header instead of sleeping out the shutdown grace.
                String::from("echo request failed 1>&2; read line"),
            ],
            "rust",
            test_core_proxy(),
            ResultQueue::new(),
            ServerStartOptions {
                file_extensions: vec![String::from("rs")],
                ..ServerStartOptions::default()
            },
        )
        .expect("test language server should spawn");

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let client_guard = client.lock().expect("client lock should succeed");
            if client_guard.status_items.contains("lsp:rust:status") {
                break;
            }
            drop(client_guard);
            assert!(Instant::now() < deadline, "stderr status was never recorded");
            thread::sleep(Duration::from_millis(2));
        }
        shutdown_language_server(&client).expect("shutdown helper should succeed");
    }

    #[test]
    fn shutdown_language_server_terminates_unresponsive_process() {
        let client = start_new_server(
            String::from("sh"),
            vec![String::from("-c"), String::from("tail -f /dev/null")],
            "rust",
            test_core_proxy(),
            ResultQueue::new(),
            ServerStartOptions {
                file_extensions: vec![String::from("rs")],
                ..ServerStartOptions::default()
            },
        )
        .expect("test language server should spawn");

        shutdown_language_server(&client).expect("shutdown helper should succeed");

        let client = client.lock().expect("client lock should succeed");
        assert!(client.exit_status().expect("exit status should be readable").is_some());
    }

    #[test]
    fn spawn_failure_does_not_echo_configured_env_values() {
        let secret = "phase4-super-secret";
        let err = match start_new_server(
            String::from("__definitely_missing_language_server__"),
            Vec::new(),
            "rust",
            test_core_proxy(),
            ResultQueue::new(),
            ServerStartOptions {
                file_extensions: vec![String::from("rs")],
                env_overrides: BTreeMap::from([(
                    String::from("XI_LSP_SECRET"),
                    String::from(secret),
                )]),
                ..ServerStartOptions::default()
            },
        ) {
            Ok(_) => panic!("spawn should fail for missing binary"),
            Err(err) => err,
        };

        match err {
            Error::ServerStart { message, .. } => assert!(!message.contains(secret)),
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn file_path_to_uri_accepts_relative_paths() {
        let uri = file_path_to_uri(Path::new("crates/xi-lsp-lib/manifest.toml"))
            .expect("relative workspace path should convert to file URI");

        assert!(uri.as_str().starts_with("file://"));
        assert!(uri.as_str().ends_with("/crates/xi-lsp-lib/manifest.toml"));
    }

    #[test]
    fn incremental_sync_reports_simple_insertions() {
        let base = Rope::from("hello world");
        let mut builder = DeltaBuilder::new(base.len());
        builder.replace(Interval::new(5, 5), Rope::from(","));
        let delta = builder.build();

        let changes = document_content_changes_from_delta(
            Some(&delta),
            |offset| {
                Ok(match offset {
                    5 => Position::new(0, 5),
                    _ => Position::new(0, offset as u32),
                })
            },
            "hello, world",
        )
        .expect("insert changes should succeed");

        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].text, ",");
        assert_eq!(changes[0].range, Some(Range::new(Position::new(0, 5), Position::new(0, 5))));
    }

    #[test]
    fn read_transport_message_parses_valid_frame() {
        let body =
            r#"{"jsonrpc":"2.0","method":"window/logMessage","params":{"type":3,"message":"ok"}}"#;
        let framed = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        let mut reader = Cursor::new(framed.into_bytes());

        let message = read_transport_message(&mut reader)
            .expect("frame should parse")
            .expect("frame should contain message");

        match message {
            lsp_server::Message::Notification(notification) => {
                assert_eq!(notification.method, "window/logMessage");
            }
            other => panic!("unexpected message: {other:?}"),
        }
    }

    #[test]
    fn read_transport_message_rejects_oversized_frame() {
        let body = format!(
            r#"{{"jsonrpc":"2.0","method":"window/logMessage","params":{{"type":3,"message":"{}"}}}}"#,
            "a".repeat(MAX_LSP_BODY_BYTES + 1)
        );
        let framed = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        let mut reader = Cursor::new(framed.into_bytes());

        let err = read_transport_message(&mut reader).expect_err("oversized frame should fail");
        assert!(err.to_string().contains("LSP message too large"));
    }

    #[test]
    fn incremental_sync_reports_simple_deletions() {
        let base = Rope::from("hello world");
        let mut builder = DeltaBuilder::new(base.len());
        builder.delete(Interval::new(5, 6));
        let delta = builder.build();

        let changes = document_content_changes_from_delta(
            Some(&delta),
            |offset| {
                Ok(match offset {
                    5 => Position::new(0, 5),
                    6 => Position::new(0, 6),
                    _ => Position::new(0, offset as u32),
                })
            },
            "helloworld",
        )
        .expect("delete changes should succeed");

        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].text, "");
        assert_eq!(changes[0].range, Some(Range::new(Position::new(0, 5), Position::new(0, 6))));
        assert_eq!(changes[0].range_length, None);
    }

    #[test]
    fn incremental_sync_uses_document_text_for_utf16_positions() {
        let base = Rope::from("😀a");
        let mut builder = DeltaBuilder::new(base.len());
        builder.replace(Interval::new(4, 4), Rope::from("!"));
        let delta = builder.build();

        let changes = document_content_changes_from_delta(
            Some(&delta),
            |offset| position_of_offset_in_document("😀!a", offset),
            "😀!a",
        )
        .expect("utf16 position conversion should succeed from document text");

        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].range, Some(Range::new(Position::new(0, 2), Position::new(0, 2))));
        assert_eq!(changes[0].range_length, None);
        assert_eq!(changes[0].text, "!");
    }

    #[test]
    fn incremental_sync_selection_replacement_falls_back_to_full_document() {
        let base = Rope::from("hello world");
        let mut builder = DeltaBuilder::new(base.len());
        builder.replace(Interval::new(0, 5), Rope::from("hi"));
        let delta = builder.build();

        let changes = document_content_changes_from_delta(
            Some(&delta),
            |_offset| Ok(Position::new(0, 0)),
            "hi world",
        )
        .expect("fallback changes should succeed");

        assert_eq!(changes.len(), 1);
        assert!(changes[0].range.is_none());
        assert_eq!(changes[0].text, "hi world");
    }

    #[test]
    fn incremental_sync_without_delta_falls_back_to_full_document() {
        let changes = document_content_changes_from_delta(
            None,
            |_offset| Ok(Position::new(0, 0)),
            "full text",
        )
        .expect("full document fallback should succeed");

        assert_eq!(changes.len(), 1);
        assert!(changes[0].range.is_none());
        assert_eq!(changes[0].text, "full text");
    }
}
