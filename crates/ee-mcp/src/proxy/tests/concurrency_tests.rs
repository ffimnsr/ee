//! Concurrent MCP proxy dispatch regression tests.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

use super::*;

#[tokio::test(flavor = "current_thread")]
async fn pending_web_call_does_not_block_concurrent_tool_call() {
    let entered = Arc::new(Notify::new());
    let released_by_test = Arc::new(AtomicBool::new(false));
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let gate_entered = Arc::clone(&entered);
    let gate_released = Arc::clone(&released_by_test);
    let backend = Arc::new(ScriptedBackend::default().with_web_search_gate(move || {
        gate_entered.notify_one();
        if release_rx.lock().expect("release lock").recv_timeout(Duration::from_secs(2)).is_ok() {
            gate_released.store(true, Ordering::SeqCst);
        }
    }));
    let (client, server) = connect(backend).await;

    let search = client.call_tool(
        CallToolRequestParams::new("ee_web_search")
            .with_arguments(arguments(json!({ "query": "rust" }))),
    );
    let roots = async {
        entered.notified().await;
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            client.call_tool(CallToolRequestParams::new("ee_workspace_roots")),
        )
        .await
        .expect("concurrent workspace_roots must not wait for the pending web call")
        .expect("workspace_roots call failed");
        let _ = release_tx.send(());
        result
    };
    let (search_result, roots_result) =
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(search, roots) })
            .await
            .expect("both proxy calls finish");

    let search_result = search_result.expect("web_search call failed");
    assert_eq!(search_result.is_error, Some(false));
    assert_eq!(roots_result.is_error, Some(false));
    assert!(roots_result.structured_content.expect("roots content")["roots"].is_array());
    assert!(
        released_by_test.load(Ordering::SeqCst),
        "workspace_roots must run while web_search is still pending"
    );

    shutdown(&client, &server);
}
