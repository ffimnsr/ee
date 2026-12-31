use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use xi_rpc::{Handler, NewlineReader, RemoteError, RpcCtx, RpcLoop, WriteTransport};

struct SinkWriter;

impl WriteTransport for SinkWriter {
    fn write_message(&mut self, _msg: &[u8]) -> io::Result<()> {
        Ok(())
    }
}

struct SlowNotifHandler {
    handled: Arc<AtomicUsize>,
    peer: xi_rpc::RawPeer<SinkWriter>,
}

impl Handler for SlowNotifHandler {
    type Notification = Value;
    type Request = Value;

    fn handle_notification(&mut self, _ctx: &RpcCtx, _rpc: Self::Notification) {
        let count = self.handled.fetch_add(1, Ordering::SeqCst) + 1;
        if count == 1 {
            // Request shutdown while dozens of notifications remain queued.
            self.peer.request_shutdown();
        }
        thread::sleep(Duration::from_millis(20));
    }

    fn handle_request(
        &mut self,
        _ctx: &RpcCtx,
        _rpc: Self::Request,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Value, RemoteError> {
        Ok(Value::Null)
    }
}

#[test]
fn request_shutdown_aborts_queued_notifications_promptly() {
    let mut input = String::new();
    for i in 0..80 {
        input.push_str(&format!(r#"{{"jsonrpc":"2.0","method":"scroll","params":{{"n":{i}}}}}"#));
        input.push('\n');
    }

    let mut rpc_loop = RpcLoop::new(SinkWriter);
    let peer = rpc_loop.get_raw_peer();
    let handled = Arc::new(AtomicUsize::new(0));
    let mut handler = SlowNotifHandler { handled: Arc::clone(&handled), peer };

    let started = Instant::now();
    let bytes = input.into_bytes();
    rpc_loop.mainloop(move || NewlineReader::new(io::Cursor::new(bytes)), &mut handler).unwrap();
    let elapsed = started.elapsed();

    assert_eq!(
        handled.load(Ordering::SeqCst),
        1,
        "mainloop must abort queued notifications after request_shutdown"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "shutdown should not drain all 80 queued notifications; took {elapsed:?}"
    );
}
