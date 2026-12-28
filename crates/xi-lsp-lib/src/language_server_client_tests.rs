use std::io;
use std::process;
use std::sync::{Arc, Mutex};

use ee_plugin_api::model::{DeltaOp, DocumentDelta};
use serde_json::json;

use crate::lsp_plugin::host_ui::HostUi;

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

struct SharedWriter(Arc<Mutex<Vec<u8>>>);

impl io::Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("output lock").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn progress_status_keys_are_namespaced_and_cleared() {
    let process = Arc::new(Mutex::new(
        process::Command::new("sh")
            .arg("-c")
            .arg("cat >/dev/null")
            .stdin(process::Stdio::piped())
            .stdout(process::Stdio::null())
            .spawn()
            .expect("test child should spawn"),
    ));
    let mut client = LanguageServerClient::new(
        Box::new(io::sink()),
        process,
        test_core_proxy(),
        ResultQueue::new(),
        String::from("rust"),
        vec![String::from("rs")],
        None,
    );

    client.handle_rust_misc_notification(
        "window/progress",
        Params::from(json!({"id": "Indexing", "title": "Indexing", "percentage": 0.5})),
    );
    assert!(client.status_items.contains("lsp:rust:progress:Indexing"));

    client.handle_rust_misc_notification(
        "window/progress",
        Params::from(json!({"id": "Indexing", "done": true})),
    );
    assert!(!client.status_items.contains("lsp:rust:progress:Indexing"));
}

#[test]
fn malformed_success_response_sets_failure_status_without_panicking() {
    let process = Arc::new(Mutex::new(
        process::Command::new("sh")
            .arg("-c")
            .arg("cat >/dev/null")
            .stdin(process::Stdio::piped())
            .stdout(process::Stdio::null())
            .spawn()
            .expect("test child should spawn"),
    ));
    let mut client = LanguageServerClient::new(
        Box::new(io::sink()),
        process,
        test_core_proxy(),
        ResultQueue::new(),
        String::from("rust"),
        vec![String::from("rs")],
        None,
    );

    client.handle_message(&json!({ "jsonrpc": "2.0", "result": { "ok": true } }).to_string());

    assert!(client.status_items.contains(&client.status_item_key()));
}

#[test]
fn send_did_change_delta_applies_delta_and_emits_incremental_notification() {
    let output = Arc::new(Mutex::new(Vec::new()));
    let process = Arc::new(Mutex::new(
        process::Command::new("sh")
            .arg("-c")
            .arg("exit 0")
            .spawn()
            .expect("test child should spawn"),
    ));
    let mut client = LanguageServerClient::new(
        Box::new(SharedWriter(Arc::clone(&output))),
        process,
        test_core_proxy(),
        ResultQueue::new(),
        String::from("rust"),
        vec![String::from("rs")],
        None,
    );
    let uri: Uri = "file:///tmp/delta.rs".parse().expect("uri should parse");
    let view_id = ViewId(3);
    client.opened_documents.insert(
        view_id,
        OpenDocumentState { uri, text: String::from("alpha\nbeta"), diagnostics: Vec::new() },
    );
    client.is_initialized = true;

    let delta = DocumentDelta { ops: vec![DeltaOp::Insert { offset: 5, text: String::from("!") }] };
    client
        .send_did_change_delta(
            view_id,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range::new(Position::new(0, 5), Position::new(0, 5))),
                range_length: None,
                text: String::from("!"),
            }],
            2,
            &delta,
        )
        .expect("incremental didChange should send");

    assert_eq!(client.opened_documents[&view_id].text, "alpha!\nbeta");
    let sent = String::from_utf8(output.lock().expect("output lock").clone())
        .expect("notification should be utf8");
    let body = sent.split_once("\r\n\r\n").expect("LSP frame header").1;
    let value: Value = serde_json::from_str(body).expect("didChange payload should parse");
    assert_eq!(value["method"], json!("textDocument/didChange"));
    assert_eq!(
        value["params"]["contentChanges"][0]["range"]["start"],
        json!({"line": 0, "character": 5})
    );
    assert_eq!(value["params"]["contentChanges"][0]["text"], json!("!"));
}

#[test]
fn publish_diagnostics_queues_results_for_matching_view() {
    let process = Arc::new(Mutex::new(
        process::Command::new("sh")
            .arg("-c")
            .arg("cat >/dev/null")
            .stdin(process::Stdio::piped())
            .stdout(process::Stdio::null())
            .spawn()
            .expect("test child should spawn"),
    ));
    let mut queue = ResultQueue::new();
    let mut client = LanguageServerClient::new(
        Box::new(io::sink()),
        process,
        test_core_proxy(),
        queue.clone(),
        String::from("rust"),
        vec![String::from("rs")],
        None,
    );
    let uri: Uri = "file:///tmp/test.rs".parse().expect("uri should parse");
    client.opened_documents.insert(
        ViewId(7),
        OpenDocumentState {
            uri: uri.clone(),
            text: String::from("fn main() {}\n"),
            diagnostics: Vec::new(),
        },
    );

    client.handle_notification(
        "textDocument/publishDiagnostics",
        Params::from(json!({
            "uri": uri,
            "diagnostics": [{
                "range": {
                    "start": { "line": 0, "character": 3 },
                    "end": { "line": 0, "character": 7 }
                },
                "severity": 1,
                "message": "boom",
                "source": "test"
            }]
        })),
    );

    let drained = queue.drain_results_for(7);
    assert_eq!(drained.len(), 1);
    match drained.into_iter().next().expect("diagnostic response expected") {
        LspResponse::Diagnostics(Ok(diagnostics)) => {
            assert_eq!(diagnostics.len(), 1);
            assert_eq!(diagnostics[0].message, "boom");
            assert_eq!(diagnostics[0].range.start, 3);
            assert_eq!(diagnostics[0].range.end, 7);
        }
        other => panic!("unexpected response: {:?}", other),
    }
}
