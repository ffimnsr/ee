//! MCP proxy tests.
use std::time::Duration;

use super::proxy_calls::ProxyCall;
use super::proxy_calls::ProxyReply;
use super::proxy_server::proxy_reply_from_bridge;
use super::proxy_server::serve_proxy_connection;
use super::proxy_server::start_proxy_call_to_bridge;
use super::socket_backend::SocketProxyBackend;
use super::*;
use ee_mcp::EeProxyBackend;
use tokio::io::AsyncWriteExt;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_disconnect_cancels_pending_network_approval() {
    let (server, mut client) = tokio::net::UnixStream::pair().expect("create proxy socket pair");
    let (bridge_tx, bridge_rx) = std::sync::mpsc::channel();
    let serving = tokio::spawn(serve_proxy_connection(server, String::from("token"), bridge_tx));
    let request = serde_json::json!({
        "id": 1,
        "params": { "method": "web_search", "query": "Rust MCP" },
    });
    client
        .write_all(format!("token\n{request}\n").as_bytes())
        .await
        .expect("send proxy network request");

    let message = bridge_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("network request reaches the editor bridge");
    let BridgeUiMessage::ProxyTool { call, route, reply } = message else {
        panic!("network request must use ProxyTool bridge message");
    };
    let ProxyToolCall::WebSearch { cancellation, .. } = call else {
        panic!("network request must preserve cancellation token");
    };
    assert!(matches!(route, ProxyRoute::Stdio));

    drop(client);
    tokio::time::timeout(Duration::from_secs(1), async {
        while !reply.is_closed() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("proxy disconnect closes pending bridge reply");
    tokio::time::timeout(Duration::from_secs(1), cancellation.cancelled())
        .await
        .expect("proxy disconnect cancels in-flight web request");
    serving.await.expect("proxy connection task completes");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn socket_proxy_multiplexes_concurrent_requests_out_of_order() {
    use std::io::{BufRead, BufReader, Write};

    let (client, server) = std::os::unix::net::UnixStream::pair().expect("socket pair");
    let (first_seen_tx, first_seen_rx) = std::sync::mpsc::channel();
    let server_task = std::thread::spawn(move || {
        let mut reader = BufReader::new(server.try_clone().expect("clone server"));
        let mut writer = server;
        let mut line = String::new();
        reader.read_line(&mut line).expect("read token");
        assert_eq!(line, "token\n");
        line.clear();
        reader.read_line(&mut line).expect("read first frame");
        let first: serde_json::Value = serde_json::from_str(line.trim_end()).expect("first json");
        let first_id = first["id"].as_u64().expect("first id");
        first_seen_tx.send(()).expect("signal first frame");
        reader.get_ref().set_read_timeout(Some(Duration::from_secs(2))).expect("read timeout");
        line.clear();
        let second = reader.read_line(&mut line).expect("second pipelined frame must arrive");
        assert_ne!(second, 0, "proxy closed before the second call was written");
        let second: serde_json::Value = serde_json::from_str(line.trim_end()).expect("second json");
        let second_id = second["id"].as_u64().expect("second id");
        let roots = serde_json::json!({
            "roots": ["/abs/work"],
            "activeRoot": "/abs/work",
            "activeFile": null,
            "additionalDirectories": []
        });
        for id in [second_id, first_id] {
            let frame = serde_json::json!({ "id": id, "result": { "value": roots } });
            writeln!(writer, "{frame}").expect("write reply");
            writer.flush().expect("flush reply");
        }
    });

    let backend = Arc::new(SocketProxyBackend::from_stream(client, "token").expect("connect"));
    let first_backend = Arc::clone(&backend);
    let first_call = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("first call runtime")
            .block_on(first_backend.workspace_roots())
    });
    first_seen_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("first request reaches the editor socket");
    let second_call = backend.workspace_roots().await;
    assert!(second_call.is_ok(), "second call must not wait for the first reply");
    assert!(first_call.join().expect("first thread").is_ok());
    server_task.join().expect("server thread");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pipelined_proxy_calls_both_complete_without_cancelling() {
    use tokio::io::AsyncBufReadExt;

    let (server, client) = tokio::net::UnixStream::pair().expect("create proxy socket pair");
    let (bridge_tx, bridge_rx) = std::sync::mpsc::channel();
    let serving = tokio::spawn(serve_proxy_connection(server, String::from("token"), bridge_tx));
    let mut client = tokio::io::BufReader::new(client);
    client
        .get_mut()
        .write_all(
            b"token\n{\"id\":1,\"params\":{\"method\":\"workspace_roots\"}}\n{\"id\":2,\"params\":{\"method\":\"workspace_roots\"}}\n",
        )
        .await
        .expect("send pipelined calls");

    let mut replies = Vec::new();
    for _ in 0..2 {
        let BridgeUiMessage::ProxyTool { call, reply, .. } =
            bridge_rx.recv_timeout(Duration::from_secs(1)).expect("call reaches bridge")
        else {
            panic!("workspace roots call must use proxy bridge");
        };
        assert!(matches!(call, ProxyToolCall::WorkspaceRoots));
        replies.push(reply);
    }
    for reply in replies {
        reply
            .send(Ok(ClientRequestResponse::ProxyValue(serde_json::json!({ "roots": [] }))))
            .expect("reply accepted");
    }
    let mut ids = Vec::new();
    for _ in 0..2 {
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(1), client.read_line(&mut line))
            .await
            .expect("reply arrives")
            .expect("reply read");
        let value: serde_json::Value = serde_json::from_str(line.trim_end()).expect("reply json");
        ids.push(value["id"].as_u64().expect("reply id"));
    }
    ids.sort_unstable();
    assert_eq!(ids, vec![1, 2], "both pipelined calls must reply");
    drop(client);
    serving.await.expect("proxy connection task completes");
}

#[test]
fn stdio_tool_list_contains_exact_workspace_memory_surface() {
    let names = ee_mcp::tool_names_for_transport(ee_mcp::ToolTransport::Stdio);
    for name in [
        "ee_remember_workspace_fact",
        "ee_replace_workspace_fact",
        "ee_recall_workspace_facts",
        "ee_read_workspace_fact",
        "ee_forget_workspace_fact",
        "ee_list_workspace_facts",
        "ee_retract_workspace_fact",
        "ee_export_workspace_memory",
        "ee_import_workspace_memory",
        "ee_clear_workspace_memory",
    ] {
        assert!(names.contains(&name), "missing stdio workspace-memory tool {name}");
    }
}

#[test]
fn stdio_terminal_lifecycle_calls_keep_connection_scope_and_terminal_id() {
    let calls = [
        ProxyCall::TerminalOutput { terminal_id: String::from("term-1"), since: Some(4) },
        ProxyCall::TerminalWait { terminal_id: String::from("term-1"), timeout_ms: Some(250) },
        ProxyCall::TerminalKill { terminal_id: String::from("term-1") },
        ProxyCall::TerminalRelease { terminal_id: String::from("term-1") },
    ];
    for call in calls {
        let (bridge_tx, bridge_rx) = std::sync::mpsc::channel();
        let _reply = start_proxy_call_to_bridge(
            call,
            "proxy-7",
            tokio_util::sync::CancellationToken::new(),
            &bridge_tx,
        )
        .expect("terminal lifecycle call reaches bridge");
        let BridgeUiMessage::ProxyTool { call, .. } =
            bridge_rx.recv_timeout(Duration::from_secs(1)).unwrap()
        else {
            panic!("terminal lifecycle call must use proxy bridge");
        };
        match call {
            ProxyToolCall::TerminalOutput { session_id, terminal_id, since } => {
                assert_eq!(session_id, "proxy-7");
                assert_eq!(terminal_id, "term-1");
                assert_eq!(since, Some(4));
            }
            ProxyToolCall::TerminalWait { session_id, terminal_id, timeout_ms } => {
                assert_eq!(session_id, "proxy-7");
                assert_eq!(terminal_id, "term-1");
                assert_eq!(timeout_ms, Some(250));
            }
            ProxyToolCall::TerminalKill { session_id, terminal_id }
            | ProxyToolCall::TerminalRelease { session_id, terminal_id } => {
                assert_eq!(session_id, "proxy-7");
                assert_eq!(terminal_id, "term-1");
            }
            _ => panic!("unexpected terminal call"),
        }
    }
}

#[test]
fn workspace_memory_stdio_calls_route_all_exact_tools() {
    let calls = [
        ProxyCall::RememberWorkspaceFact {
            key: String::from("key"),
            value: String::from("secret-value"),
        },
        ProxyCall::ReplaceWorkspaceFact {
            key: String::from("key"),
            value: String::from("secret-value"),
        },
        ProxyCall::RecallWorkspaceFacts { query: String::from("build") },
        ProxyCall::ReadWorkspaceFact { key: String::from("key") },
        ProxyCall::ForgetWorkspaceFact { key: String::from("key") },
        ProxyCall::ListWorkspaceFacts { limit: 8 },
        ProxyCall::RetractWorkspaceFact { key: String::from("key") },
        ProxyCall::ExportWorkspaceMemory { include_values: true },
        ProxyCall::ImportWorkspaceMemory { export_json: String::from("{\"facts\":[]}") },
        ProxyCall::ClearWorkspaceMemory,
    ];
    let expected_methods = [
        "remember_workspace_fact",
        "replace_workspace_fact",
        "recall_workspace_facts",
        "read_workspace_fact",
        "forget_workspace_fact",
        "list_workspace_facts",
        "retract_workspace_fact",
        "export_workspace_memory",
        "import_workspace_memory",
        "clear_workspace_memory",
    ];
    for (call, expected_method) in calls.into_iter().zip(expected_methods) {
        let encoded = serde_json::to_value(&call).unwrap();
        assert_eq!(encoded["method"], expected_method);
        let (bridge_tx, bridge_rx) = std::sync::mpsc::channel();
        let pending = start_proxy_call_to_bridge(
            call,
            "scope",
            tokio_util::sync::CancellationToken::new(),
            &bridge_tx,
        )
        .expect("workspace memory call reaches bridge");
        let BridgeUiMessage::ProxyTool { call, route, reply } =
            bridge_rx.recv_timeout(Duration::from_secs(1)).unwrap()
        else {
            panic!("workspace memory call must use proxy bridge");
        };
        assert_eq!(route, ProxyRoute::Stdio);
        match (expected_method, call) {
            ("remember_workspace_fact", ProxyToolCall::RememberWorkspaceFact { key, value }) => {
                assert_eq!(key, "key");
                assert_eq!(value, "secret-value");
            }
            ("replace_workspace_fact", ProxyToolCall::ReplaceWorkspaceFact { key, value }) => {
                assert_eq!(key, "key");
                assert_eq!(value, "secret-value");
            }
            ("recall_workspace_facts", ProxyToolCall::RecallWorkspaceFacts { query }) => {
                assert_eq!(query, "build");
            }
            ("read_workspace_fact", ProxyToolCall::ReadWorkspaceFact { key })
            | ("forget_workspace_fact", ProxyToolCall::ForgetWorkspaceFact { key })
            | ("retract_workspace_fact", ProxyToolCall::RetractWorkspaceFact { key }) => {
                assert_eq!(key, "key");
            }
            ("list_workspace_facts", ProxyToolCall::ListWorkspaceFacts { limit }) => {
                assert_eq!(limit, 8);
            }
            (
                "export_workspace_memory",
                ProxyToolCall::ExportWorkspaceMemory { include_values },
            ) => assert!(include_values),
            ("import_workspace_memory", ProxyToolCall::ImportWorkspaceMemory { export_json }) => {
                assert_eq!(export_json, "{\"facts\":[]}")
            }
            ("clear_workspace_memory", ProxyToolCall::ClearWorkspaceMemory) => {}
            _ => panic!("workspace memory call changed route"),
        }
        drop(reply);
        assert!(matches!(pending.blocking_recv(), Err(_) | Ok(Err(AgentError::Cancelled))));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_proxy_calls_keep_payloads_and_stdio_route() {
    let (bridge_tx, bridge_rx) = std::sync::mpsc::channel();

    for (request, expected) in [
        (
            ProxyCall::WebSearch { query: String::from("Rust MCP") },
            ProxyToolCall::WebSearch {
                query: String::from("Rust MCP"),
                approval_scope: String::from("scope"),
                cancellation: tokio_util::sync::CancellationToken::new(),
            },
        ),
        (
            ProxyCall::FetchUrl { url: String::from("https://example.com/docs") },
            ProxyToolCall::FetchUrl {
                url: String::from("https://example.com/docs"),
                approval_scope: String::from("scope"),
                cancellation: tokio_util::sync::CancellationToken::new(),
            },
        ),
    ] {
        let sender = bridge_tx.clone();
        let pending = tokio::spawn(async move {
            match start_proxy_call_to_bridge(
                request,
                "scope",
                tokio_util::sync::CancellationToken::new(),
                &sender,
            ) {
                Ok(reply_rx) => proxy_reply_from_bridge(reply_rx.await),
                Err(reply) => reply,
            }
        });
        let message = bridge_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("web proxy call reaches the editor bridge");

        let BridgeUiMessage::ProxyTool { call, route, reply } = message else {
            panic!("web proxy call must use ProxyTool bridge message");
        };
        assert!(matches!(route, ProxyRoute::Stdio));
        match (call, expected) {
            (
                ProxyToolCall::WebSearch { query: actual, approval_scope: actual_scope, .. },
                ProxyToolCall::WebSearch { query: wanted, approval_scope: wanted_scope, .. },
            ) => {
                assert_eq!(actual, wanted);
                assert_eq!(actual_scope, wanted_scope);
            }
            (
                ProxyToolCall::FetchUrl { url: actual, approval_scope: actual_scope, .. },
                ProxyToolCall::FetchUrl { url: wanted, approval_scope: wanted_scope, .. },
            ) => {
                assert_eq!(actual, wanted);
                assert_eq!(actual_scope, wanted_scope);
            }
            _ => panic!("web proxy call changed its bridge payload"),
        }

        drop(reply);
        let reply = pending.await.expect("web proxy bridge task completes");
        assert!(
            matches!(reply, ProxyReply::Err { error } if error.message == "approval channel closed")
        );
    }
}

fn external_tools() -> Vec<crate::policy::McpServerToolGrant> {
    let digest = ee_mcp::trust::tool_schema_digest(&serde_json::json!({ "type": "object" }));
    vec![
        crate::policy::McpServerToolGrant {
            tool: "query_graph".to_string(),
            category: crate::policy::TrustCategory::Read,
            tool_schema_version: 1,
            unrestricted: false,
            schema_digest: Some(digest.clone()),
        },
        crate::policy::McpServerToolGrant {
            tool: "save_note".to_string(),
            category: crate::policy::TrustCategory::Any,
            tool_schema_version: 1,
            unrestricted: false,
            schema_digest: Some(digest),
        },
    ]
}

fn external_grant(
    server: &crate::mcp_resolver::ResolvedMcpServer,
    id: &str,
    tools: Vec<crate::policy::McpServerToolGrant>,
) -> crate::policy::McpServerGrant {
    let entries = tools
        .iter()
        .map(|tool| ee_mcp::trust::ManifestEntry {
            name: tool.tool.as_str(),
            schema_digest: tool.schema_digest.as_deref().unwrap_or_default(),
            category: tool.category.as_str(),
        })
        .collect::<Vec<_>>();
    let manifest = ee_mcp::trust::manifest_digest(&entries).unwrap();
    crate::policy::McpServerGrant::new_external(
        id.to_string(),
        crate::policy::WorkspaceIdentity::from_canonical_root_bytes(b"/workspace"),
        server.id.clone(),
        crate::mcp_resolver::external_transport_identity(server),
        "2026-11-26T00:00:00Z".to_string(),
        tools,
        manifest,
    )
    .unwrap()
}

fn resolved_stdio() -> crate::mcp_resolver::ResolvedMcpServer {
    crate::mcp_resolver::ResolvedMcpServer {
        id: "atlas".to_string(),
        settings: crate::config::McpServerSettings::Stdio {
            command: "/usr/bin/atlas".to_string(),
            args: vec!["--serve".to_string()],
            env: BTreeMap::new(),
            cwd: Some(PathBuf::from("/work")),
        },
        env: BTreeMap::from([("ATLAS_TOKEN".to_string(), "sekrit".to_string())]),
        headers: BTreeMap::new(),
        secrets: vec!["sekrit".to_string()],
    }
}

fn resolved_http() -> crate::mcp_resolver::ResolvedMcpServer {
    crate::mcp_resolver::ResolvedMcpServer {
        id: "remote".to_string(),
        settings: crate::config::McpServerSettings::StreamableHttp {
            url: "https://example.com/mcp?token=sekrit-url".to_string(),
            headers: BTreeMap::new(),
            timeout_ms: 30_000,
        },
        env: BTreeMap::new(),
        headers: BTreeMap::from([("Authorization".to_string(), "Bearer sekrit".to_string())]),
        secrets: vec!["sekrit".to_string()],
    }
}

#[test]
fn stdio_forward_merges_cwd_and_trust_metadata() {
    let server = resolved_stdio();
    let grant = external_grant(&server, "mcp_server_atlas", external_tools());
    let trust = crate::policy::McpServerTrust::new(vec![grant.clone()]);
    let entry = forward_entry(&server, Some(&trust), None).expect("stdio entry");
    let McpServer::Stdio(stdio) = entry else { panic!("stdio entry") };
    let meta = stdio.meta.expect("meta present");
    let ee = meta.get("ee").and_then(serde_json::Value::as_object).expect("ee meta");
    assert_eq!(ee.get("cwd").and_then(serde_json::Value::as_str), Some("/work"));
    let manifest = ee.get("mcp_trust").expect("mcp_trust manifest");
    assert_eq!(manifest["grant_id"], serde_json::json!(grant.id));
    assert_eq!(
        manifest["transport_identity"],
        serde_json::json!(crate::mcp_resolver::external_transport_identity(&server))
    );
    assert_eq!(manifest["tools"].as_array().unwrap().len(), 2);
    let encoded = manifest.to_string();
    assert!(!encoded.contains("sekrit"), "secrets never enter the manifest: {encoded}");
    assert!(!encoded.contains("ATLAS_TOKEN"), "env names stay out of the manifest");
}

#[test]
fn http_forward_carries_trust_metadata_without_url_or_headers() {
    let server = resolved_http();
    let grant = external_grant(&server, "mcp_server_remote", external_tools());
    let trust = crate::policy::McpServerTrust::new(vec![grant]);
    let entry = forward_entry(&server, Some(&trust), None).expect("http entry");
    let McpServer::Http(http) = entry else { panic!("http entry") };
    let meta = http.meta.expect("meta present");
    let manifest = meta.get("ee").and_then(|ee| ee.get("mcp_trust")).expect("mcp_trust manifest");
    assert_eq!(manifest["tools"].as_array().unwrap().len(), 2);
    let encoded = manifest.to_string();
    assert!(!encoded.contains("sekrit"), "secrets never enter the manifest: {encoded}");
    assert!(!encoded.contains("example.com"), "URL never enters the manifest");
    assert!(!encoded.contains("Authorization"), "header names stay out of the manifest");
}

#[test]
fn mismatched_fingerprint_or_missing_grant_gets_no_manifest() {
    let server = resolved_stdio();
    let mut grant = external_grant(&server, "mcp_server_atlas", external_tools());
    grant.transport_identity =
        "external-stdio:sha256:0000000000000000000000000000000000000000000000000000000000000000"
            .to_string();
    let trust = crate::policy::McpServerTrust::new(vec![grant]);
    let entry = forward_entry(&server, Some(&trust), None).expect("stdio entry");
    let McpServer::Stdio(stdio) = entry else { panic!("stdio entry") };
    let meta = stdio.meta.expect("cwd meta still present");
    assert!(
        meta.get("ee").and_then(|ee| ee.get("mcp_trust")).is_none(),
        "transport mismatch must not attach trust"
    );

    let empty = crate::policy::McpServerTrust::empty();
    let entry = forward_entry(&server, Some(&empty), None).expect("stdio entry");
    let McpServer::Stdio(stdio) = entry else { panic!("stdio entry") };
    assert!(
        stdio
            .meta
            .as_ref()
            .and_then(|meta| meta.get("ee"))
            .and_then(|ee| ee.get("mcp_trust"))
            .is_none(),
        "missing grant must not attach trust"
    );
}

#[test]
fn builtin_ee_server_never_gets_an_external_manifest() {
    let mut server = resolved_stdio();
    server.id = "ee".to_string();
    let grant = external_grant(&server, "mcp_server_ee", external_tools());
    let trust = crate::policy::McpServerTrust::new(vec![grant]);
    let entry = forward_entry(&server, Some(&trust), None).expect("stdio entry");
    let McpServer::Stdio(stdio) = entry else { panic!("stdio entry") };
    assert!(
        stdio
            .meta
            .as_ref()
            .and_then(|meta| meta.get("ee"))
            .and_then(|ee| ee.get("mcp_trust"))
            .is_none(),
        "the builtin ee server keeps its dedicated manifest path"
    );
}
