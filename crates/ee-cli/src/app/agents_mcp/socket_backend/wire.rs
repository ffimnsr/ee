//! Socket proxy wire framing and reply helpers.

use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use super::SocketProxyState;
use crate::app::agents_mcp::PROXY_MAX_FRAME_BYTES;

pub(super) fn reader_loop(mut reader: BufReader<UnixStream>, state: Arc<SocketProxyState>) {
    let mut line = String::new();
    loop {
        line.clear();
        match read_bounded_line_sync(&mut reader, &mut line) {
            Ok(Some(())) => {}
            Ok(None) => {
                fail_pending(&state, "editor closed the proxy connection");
                return;
            }
            Err(message) => {
                fail_pending(&state, &message);
                return;
            }
        }
        let value: serde_json::Value = match serde_json::from_str(line.trim_end()) {
            Ok(value) => value,
            Err(error) => {
                let message = format!("proxy reply invalid: {error}");
                fail_pending(&state, &message);
                return;
            }
        };
        let Some(id) = value.get("id").and_then(serde_json::Value::as_u64) else {
            continue;
        };
        let sender = state.pending.lock().expect("proxy pending poisoned").remove(&id);
        if let Some(sender) = sender {
            let _ = sender.send(parse_reply_frame(&value));
        }
    }
}

fn parse_reply_frame(
    value: &serde_json::Value,
) -> Result<serde_json::Value, ee_mcp::ProxyToolError> {
    let error = |message: &str| ee_mcp::ProxyToolError {
        message: message.to_owned(),
        is_permission_denied: false,
    };
    let result = value.get("result").ok_or_else(|| error("proxy reply missing result"))?;
    if let Some(reply_error) = result.get("error") {
        return Err(ee_mcp::ProxyToolError {
            message: reply_error
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("proxy error")
                .to_string(),
            is_permission_denied: reply_error
                .get("denied")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        });
    }
    result.get("value").cloned().ok_or_else(|| error("proxy reply missing value"))
}

fn read_bounded_line_sync(
    reader: &mut BufReader<UnixStream>,
    output: &mut String,
) -> Result<Option<()>, String> {
    let mut bytes = Vec::new();
    loop {
        let buffer = reader.fill_buf().map_err(|error| error.to_string())?;
        if buffer.is_empty() {
            if bytes.is_empty() {
                return Ok(None);
            }
            break;
        }
        let (chunk, consumed) = match buffer.iter().position(|byte| *byte == b'\n') {
            Some(position) => (&buffer[..=position], position + 1),
            None => (buffer, buffer.len()),
        };
        if bytes.len() + chunk.len() > PROXY_MAX_FRAME_BYTES {
            return Err(String::from("proxy reply exceeds the frame cap"));
        }
        bytes.extend_from_slice(chunk);
        let newline = chunk.ends_with(b"\n");
        reader.consume(consumed);
        if newline {
            break;
        }
    }
    *output = String::from_utf8(bytes).map_err(|error| error.to_string())?;
    Ok(Some(()))
}

fn fail_pending(state: &SocketProxyState, message: &str) {
    let senders: Vec<_> =
        state.pending.lock().expect("proxy pending poisoned").drain().map(|(_, tx)| tx).collect();
    for sender in senders {
        let _ = sender.send(Err(ee_mcp::ProxyToolError {
            message: message.to_owned(),
            is_permission_denied: false,
        }));
    }
}

pub(super) fn proxy_value<T: serde::de::DeserializeOwned>(
    value: &Result<serde_json::Value, String>,
    operation: &str,
) -> Result<T, ee_mcp::ProxyToolError> {
    let value = value.as_ref().map_err(|message| ee_mcp::ProxyToolError {
        message: message.clone(),
        is_permission_denied: false,
    })?;
    serde_json::from_value(value.clone()).map_err(|error| ee_mcp::ProxyToolError {
        message: format!("proxy {operation} reply invalid: {error}"),
        is_permission_denied: false,
    })
}

pub(super) fn proxy_tool_value<T: serde::de::DeserializeOwned>(
    value: Result<serde_json::Value, ee_mcp::ProxyToolError>,
    operation: &str,
) -> Result<T, ee_mcp::ProxyToolError> {
    let value = value?;
    serde_json::from_value(value).map_err(|error| ee_mcp::ProxyToolError {
        message: format!("proxy {operation} reply invalid: {error}"),
        is_permission_denied: false,
    })
}
