//! Web-context dispatch and network-trust regressions.
//!
//! These tests inject a fake web transport so slow/network behavior stays
//! deterministic and never touches the real network.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ee_agent_host::web_context::{WebTransport, WebTransportRequest, WebTransportResponse};
use ee_agent_host::{AgentWebContextConfig, WebContextError, WebContextService, WebFetchRequest};
use futures::future::BoxFuture;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::app::agents_mcp::{ProxyRoute, ProxyToolCall};
use crate::app::{App, BridgeUiMessage};
use crate::tests::agent_bridge::{agents_app_in, base_script};
use crate::tests::helpers::pin_workspace_root;

const PUBLIC_IP: &str = "93.184.216.34";

struct SlowFetchTransport {
    started: Arc<AtomicBool>,
    release: Arc<Notify>,
}

impl WebTransport for SlowFetchTransport {
    fn resolve<'a>(
        &'a self,
        _host: &'a str,
        _cancellation: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<IpAddr>, WebContextError>> {
        Box::pin(async move { Ok(vec![PUBLIC_IP.parse().expect("public ip")]) })
    }

    fn request<'a>(
        &'a self,
        _request: &'a WebTransportRequest,
        _cancellation: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<WebTransportResponse, WebContextError>> {
        Box::pin(async move {
            self.started.store(true, Ordering::SeqCst);
            self.release.notified().await;
            let mut headers = BTreeMap::new();
            headers.insert(String::from("content-type"), String::from("text/plain"));
            Ok(WebTransportResponse {
                status: 200,
                headers,
                body: b"slow ok".to_vec(),
                body_truncated: false,
                connected_peer: PUBLIC_IP.parse().expect("public ip"),
            })
        })
    }
}

fn app_with_slow_web_service() -> (App, tempfile::TempDir, Arc<AtomicBool>, Arc<Notify>) {
    let temp = tempfile::tempdir().expect("workspace tempdir");
    let (mut app, _fake) = agents_app_in(&temp, base_script());
    pin_workspace_root(&mut app, &temp);
    let started = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    let transport =
        SlowFetchTransport { started: Arc::clone(&started), release: Arc::clone(&release) };
    let mut config = AgentWebContextConfig::default();
    config.preapproved_hosts.insert(String::from("docs.example"));
    let service = Arc::new(WebContextService::new(config, transport).expect("web context service"));
    app.set_web_context_service_for_test(service);
    (app, temp, started, release)
}

fn wait_started(started: &AtomicBool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !started.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "background transport never started");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn slow_web_call_does_not_block_unrelated_tool_handling() {
    let (mut app, _temp, started, release) = app_with_slow_web_service();
    App::reset_web_dispatch_count_for_test();

    let begin = Instant::now();
    let mut web_reply =
        app.queue_network_fetch_request_for_test("docs.example", CancellationToken::new());
    assert!(
        begin.elapsed() < Duration::from_millis(500),
        "web dispatch must return to the UI loop immediately"
    );
    assert_eq!(App::web_dispatch_count_for_test(), 1);
    assert!(app.agents.approvals.is_empty(), "preapproved host must not prompt");

    wait_started(&started);
    assert!(web_reply.try_recv().is_err(), "slow background call is still pending");

    let (reply_tx, mut reply_rx) = tokio::sync::oneshot::channel();
    app.agents
        .bridge_tx
        .send(BridgeUiMessage::ProxyTool {
            call: ProxyToolCall::WorkspaceRoots,
            route: ProxyRoute::Stdio,
            reply: reply_tx,
        })
        .expect("queue unrelated tool request");
    let tool_begin = Instant::now();
    app.pump_bridge_requests();
    assert!(
        tool_begin.elapsed() < Duration::from_millis(500),
        "unrelated bridge tool handling must stay responsive"
    );
    let roots = reply_rx.try_recv().expect("unrelated tool resolves");
    assert!(roots.is_ok(), "workspace roots failed: {roots:?}");
    assert!(web_reply.try_recv().is_err(), "web call must still be blocked");

    release.notify_one();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        app.pump_bridge_requests();
        match web_reply.try_recv() {
            Ok(result) => {
                assert!(result.is_ok(), "released web call failed: {result:?}");
                break;
            }
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                panic!("released web call closed without reply");
            }
        }
        assert!(Instant::now() < deadline, "background web completion never reached UI loop");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn cancelled_slow_web_call_drops_reply_without_posting_stale_result() {
    let (mut app, _temp, started, release) = app_with_slow_web_service();
    App::reset_web_dispatch_count_for_test();
    let cancellation = CancellationToken::new();
    let mut web_reply =
        app.queue_network_fetch_request_for_test("docs.example", cancellation.clone());
    wait_started(&started);
    cancellation.cancel();
    release.notify_one();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        app.pump_bridge_requests();
        match web_reply.try_recv() {
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => break,
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            Ok(result) => panic!("cancelled web call must not reply: {result:?}"),
        }
        assert!(Instant::now() < deadline, "cancelled web call never closed on the UI loop");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn fetch_initial_host_validates_public_https_url() {
    let service = WebContextService::new(
        AgentWebContextConfig::default(),
        SlowFetchTransport {
            started: Arc::new(AtomicBool::new(false)),
            release: Arc::new(Notify::new()),
        },
    )
    .expect("web context service");
    let valid = service
        .fetch_initial_host(&WebFetchRequest { url: String::from("https://docs.example/page") })
        .expect("valid https host");
    assert_eq!(valid, "docs.example");
    assert!(
        service
            .fetch_initial_host(&WebFetchRequest { url: String::from("http://docs.example/page") })
            .is_err()
    );
}
