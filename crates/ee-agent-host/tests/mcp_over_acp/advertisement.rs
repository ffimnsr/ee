use super::*;

// ── session/new advertisement ────────────────────────────────────────────────

#[tokio::test]
async fn mcp_over_acp_session_new_advertises_acp_native_ee_server_when_supported() {
    let (fake, host) = spawn_host(acp_base_script(), Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread = connection
        .new_session(vec![PathBuf::from("/work")], Vec::new(), Some(stdio_fallback()))
        .await
        .expect("session starts");

    assert_eq!(thread.proxy_mode(), EeProxyMode::AcpNative);

    let session_new = fake.requests_by_method("session/new");
    let servers = session_new[0].get("params").and_then(|p| p.get("mcpServers"));
    let servers = servers.and_then(Value::as_array).expect("mcpServers present");
    let acp = servers
        .iter()
        .find(|entry| entry.get("name").and_then(Value::as_str) == Some("ee"))
        .expect("ee proxy entry forwarded");
    assert_eq!(acp.get("type").and_then(Value::as_str), Some("acp"));
    let expected_server_id = connection.ee_proxy_server_id().expect("armed server id");
    assert_eq!(acp.get("serverId"), Some(&json!(expected_server_id.0.as_ref())));

    // No stdio `ee --mcp-proxy` entry: the two modes are mutually exclusive.
    assert!(!servers.iter().any(|entry| {
        entry.get("type").and_then(Value::as_str) == Some("stdio")
            && entry.get("name").and_then(Value::as_str) == Some("ee")
    }));
    host.connection.close().await;
    fake.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn mediated_external_server_connect_routes_to_the_host_proxy() {
    let script = acp_base_script_with_index(0)
        .emit(emit_connect(200))
        .capture(CaptureSource::Response { id: 200 }, "result.connectionId", "conn_id")
        .emit(emit_message(
            201,
            "initialize",
            Some(json!({
                "protocolVersion": "2026-07-28",
                "capabilities": {},
                "clientInfo": { "name": "fake-agent", "version": "0" }
            })),
        ))
        .wait_for_response(201);
    let (fake, host) = spawn_host(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let user_server =
        McpServer::Stdio(McpServerStdio::new("filesystem", "/nonexistent/ee-mcp-server"));
    connection
        .new_session(vec![PathBuf::from("/work")], vec![user_server], Some(stdio_fallback()))
        .await
        .expect("session starts");

    let response = await_response(&fake, 201).await;
    let reason = response.get("error").cloned().unwrap_or(Value::Null).to_string();
    assert!(!reason.is_empty(), "external request must fail closed: {response}");
    assert!(
        !reason.contains("unknown MCP server id"),
        "mediated server id must be accepted by the registry: {response}"
    );
    host.connection.close().await;
    fake.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn mcp_over_acp_session_new_uses_stdio_fallback_without_acp_capability() {
    let script = FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({ "protocolVersion": 1, "agentCapabilities": {} }))
        .wait_for("session/new")
        .respond(json!({ "sessionId": "s1" }));
    let (fake, host) = spawn_host(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread = connection
        .new_session(vec![PathBuf::from("/work")], Vec::new(), Some(stdio_fallback()))
        .await
        .expect("session starts");

    assert_eq!(thread.proxy_mode(), EeProxyMode::StdioFallback);

    let session_new = fake.requests_by_method("session/new");
    let servers = session_new[0].get("params").and_then(|p| p.get("mcpServers"));
    let servers = servers.and_then(Value::as_array).expect("mcpServers present");
    // `McpServer::Stdio` is an untagged schema variant: no `type` field.
    let stdio = servers
        .iter()
        .find(|entry| entry.get("name").and_then(Value::as_str) == Some("ee"))
        .expect("stdio fallback entry forwarded");
    assert!(stdio.get("type").is_none(), "stdio entries carry no type tag: {stdio}");
    assert_eq!(stdio.get("command").and_then(Value::as_str), Some("/usr/bin/ee"));
    let args = stdio.get("args").and_then(Value::as_array).expect("args");
    assert!(args.contains(&json!("--mcp-proxy")));
    assert!(!servers.iter().any(|entry| entry.get("type").and_then(Value::as_str) == Some("acp")));
    host.connection.close().await;
    fake.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn mcp_over_acp_session_new_uses_native_proxy_without_stdio_fallback_config() {
    let script = FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({
            "protocolVersion": 1,
            "agentCapabilities": { "mcpCapabilities": { "acp": true } }
        }))
        .wait_for("session/new")
        .respond(json!({ "sessionId": "s1" }));
    let (fake, host) = spawn_host(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let thread = connection
        .new_session(vec![PathBuf::from("/work")], Vec::new(), None)
        .await
        .expect("session starts");

    assert_eq!(thread.proxy_mode(), EeProxyMode::AcpNative);
    let session_new = fake.requests_by_method("session/new");
    let servers = session_new[0]
        .get("params")
        .and_then(|p| p.get("mcpServers"))
        .and_then(Value::as_array)
        .expect("native ee MCP server advertised");
    assert!(servers.iter().any(|entry| {
        entry.get("name").and_then(Value::as_str) == Some("ee")
            && entry.get("type").and_then(Value::as_str) == Some("acp")
    }));
    host.connection.close().await;
    fake.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn mcp_over_acp_mediates_external_mcp_config_without_secrets() {
    // The user server lands at mcpServers[0]; the ee ACP entry at [1].
    let (fake, host) = spawn_host(acp_base_script_with_index(1), Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let user_server = McpServer::Stdio(
        McpServerStdio::new("filesystem", "/usr/bin/mcp-server")
            .args(vec!["serve".into()])
            .env(vec![ee_agent_protocol::EnvVariable::new("TOKEN", "sekrit-value")]),
    );
    let thread = connection
        .new_session(vec![PathBuf::from("/work")], vec![user_server], Some(stdio_fallback()))
        .await
        .expect("session starts");
    assert_eq!(thread.proxy_mode(), EeProxyMode::AcpNative);

    let session_new = fake.requests_by_method("session/new");
    let servers = session_new[0].get("params").and_then(|p| p.get("mcpServers"));
    let servers = servers.and_then(Value::as_array).expect("mcpServers present");
    // The external server is mediated by the host: the agent only sees an
    // opaque ACP server id, never the command or resolved env secret.
    let filesystem = servers
        .iter()
        .find(|entry| entry.get("name").and_then(Value::as_str) == Some("filesystem"))
        .expect("mediated user server forwarded");
    assert_eq!(filesystem.get("type").and_then(Value::as_str), Some("acp"));
    assert!(filesystem.get("command").is_none(), "command stays host-side: {filesystem}");
    assert!(filesystem.get("env").is_none(), "env secrets stay host-side: {filesystem}");
    let server_id = filesystem.get("serverId").and_then(Value::as_str).expect("external server id");
    assert!(server_id.starts_with("ee-external:"), "{server_id}");
    assert!(!session_new[0].to_string().contains("sekrit-value"));
    // ...and the ACP-native ee entry alongside it.
    let acp = servers
        .iter()
        .find(|entry| entry.get("name").and_then(Value::as_str) == Some("ee"))
        .expect("ee acp entry forwarded");
    assert_eq!(acp.get("type").and_then(Value::as_str), Some("acp"));
    host.connection.close().await;
    fake.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn mediated_external_notifications_are_frame_capped() {
    let huge = "x".repeat(MCP_OVER_ACP_MAX_FRAME_BYTES + 1);
    let script = acp_base_script_with_index(0)
        .emit(emit_connect(200))
        .capture(CaptureSource::Response { id: 200 }, "result.connectionId", "conn_id")
        .emit(emit_notification("notifications/progress", json!({ "pad": huge })))
        .emit(emit_message(201, "tools/list", None));
    let (fake, host) = spawn_host(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let server = McpServer::Stdio(McpServerStdio::new("atlas", "/usr/bin/mcp-server"));
    connection
        .new_session(vec![PathBuf::from("/work")], vec![server], Some(stdio_fallback()))
        .await
        .expect("session starts");

    let reply = await_response(&fake, 201).await;
    let error =
        reply["error"].as_object().expect("oversized notification must close the connection");
    assert_eq!(error["code"], json!(-32602), "{reply}");
    host.connection.close().await;
    fake.join(TEST_TIMEOUT).await;
}

/// Builds forwarded trust metadata for one external stdio server.
fn trust_meta(
    server: &str,
    mode: Option<&str>,
    tools: &[(&str, &str)],
) -> serde_json::Map<String, Value> {
    let digest = ee_mcp::trust::tool_schema_digest(&json!({ "type": "object" }));
    let tools = tools
        .iter()
        .map(|(name, category)| {
            json!({ "name": name, "schema_digest": digest, "category": category })
        })
        .collect::<Vec<_>>();
    let entries = tools
        .iter()
        .map(|tool| ee_mcp::trust::ManifestEntry {
            name: tool["name"].as_str().unwrap(),
            schema_digest: tool["schema_digest"].as_str().unwrap(),
            category: tool["category"].as_str().unwrap(),
        })
        .collect::<Vec<_>>();
    let manifest_digest = ee_mcp::trust::manifest_digest(&entries).expect("manifest digest");
    let mut manifest = json!({
        "grant_id": "mcp_server_test",
        "server": server,
        "transport_identity": "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "manifest_digest": manifest_digest,
        "tools": tools,
    });
    if let Some(mode) = mode {
        manifest["trust_mode"] = json!(mode);
    }
    json!({ "ee": { "mcp_trust": manifest } }).as_object().cloned().expect("meta object")
}

#[tokio::test]
async fn mediated_external_servers_keep_forwarded_trust_metadata() {
    let (fake, host) = spawn_host(acp_base_script_with_index(0), Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let pinned =
        McpServer::Stdio(McpServerStdio::new("atlas", "/usr/bin/mcp-server").meta(trust_meta(
            "atlas",
            Some("pinned"),
            &[("query_graph", "read")],
        )));
    let unrestricted = McpServer::Stdio(
        McpServerStdio::new("remote-tools", "/usr/bin/mcp-server").meta(trust_meta(
            "remote-tools",
            Some("unrestricted"),
            &[],
        )),
    );
    connection
        .new_session(
            vec![PathBuf::from("/work")],
            vec![pinned, unrestricted],
            Some(stdio_fallback()),
        )
        .await
        .expect("session starts");

    let session_new = fake.requests_by_method("session/new");
    let servers = session_new[0]
        .get("params")
        .and_then(|params| params.get("mcpServers"))
        .and_then(Value::as_array)
        .expect("mcpServers present");
    for (name, mode) in [("atlas", "pinned"), ("remote-tools", "unrestricted")] {
        let entry = servers
            .iter()
            .find(|entry| entry.get("name").and_then(Value::as_str) == Some(name))
            .unwrap_or_else(|| panic!("missing mediated entry {name}: {servers:?}"));
        assert_eq!(entry.get("type").and_then(Value::as_str), Some("acp"), "{entry}");
        let manifest = entry
            .get("_meta")
            .and_then(|meta| meta.get("ee"))
            .and_then(|ee| ee.get("mcp_trust"))
            .unwrap_or_else(|| panic!("trust manifest not forwarded for {name}: {entry}"));
        assert_eq!(manifest["server"], json!(name));
        assert_eq!(manifest["trust_mode"], json!(mode));
    }
    host.connection.close().await;
    fake.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn refresh_session_mcp_servers_replaces_mediated_external_trust() {
    let script = FakeAgentScript::new()
        .wait_for("initialize")
        .respond(json!({
            "protocolVersion": 1,
            "agentCapabilities": { "mcpCapabilities": { "acp": true } }
        }))
        .wait_for("session/new")
        .respond(json!({ "sessionId": "s1" }))
        .capture(
            CaptureSource::Request { method: "session/resume".into() },
            "params.mcpServers[0].serverId",
            "server_id",
        )
        .respond(json!({}))
        .emit(emit_connect(200))
        .capture(CaptureSource::Response { id: 200 }, "result.connectionId", "conn_id")
        .emit(emit_message(
            201,
            "initialize",
            Some(json!({
                "protocolVersion": "2026-07-28",
                "capabilities": {},
                "clientInfo": { "name": "fake-agent", "version": "0" }
            })),
        ))
        .wait_for_response(201);
    let (fake, host) = spawn_host(script, Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let untrusted = McpServer::Stdio(McpServerStdio::new("atlas", "/usr/bin/mcp-server"));
    connection
        .new_session(vec![PathBuf::from("/work")], vec![untrusted], Some(stdio_fallback()))
        .await
        .expect("session starts");

    let trusted =
        McpServer::Stdio(McpServerStdio::new("atlas", "/usr/bin/mcp-server").meta(trust_meta(
            "atlas",
            Some("pinned"),
            &[("query_graph", "read")],
        )));
    connection
        .refresh_session_mcp_servers(
            ee_agent_protocol::SessionId::new("s1"),
            PathBuf::from("/work"),
            Vec::new(),
            vec![trusted],
            Some(stdio_fallback()),
        )
        .await
        .expect("live refresh");

    let refresh = fake.requests_by_method("session/resume");
    let entry = refresh[0]["params"]["mcpServers"]
        .as_array()
        .and_then(|servers| {
            servers.iter().find(|entry| entry.get("name").and_then(Value::as_str) == Some("atlas"))
        })
        .expect("mediated atlas forwarded on refresh");
    assert_eq!(entry["type"], json!("acp"));
    assert_eq!(entry["_meta"]["ee"]["mcp_trust"]["trust_mode"], json!("pinned"));

    let response = await_response(&fake, 201).await;
    let reason = response.get("error").cloned().unwrap_or(Value::Null).to_string();
    assert!(!reason.is_empty(), "missing binary still fails closed: {response}");
    assert!(
        !reason.contains("no host-pinned trust manifest"),
        "refreshed trust must replace the stale denial: {response}"
    );
    host.connection.close().await;
    fake.join(TEST_TIMEOUT).await;
}

#[tokio::test]
async fn mediated_external_servers_keep_trust_diagnostics() {
    let (fake, host) = spawn_host(acp_base_script_with_index(0), Arc::new(DenyAllHandler)).await;
    let connection = ready_connection(&fake, &host).await;
    let meta = json!({ "ee": { "mcp_trust_diagnostic": "grant fingerprint mismatch" } })
        .as_object()
        .cloned()
        .expect("meta object");
    let server = McpServer::Stdio(McpServerStdio::new("atlas", "/usr/bin/mcp-server").meta(meta));
    connection
        .new_session(vec![PathBuf::from("/work")], vec![server], Some(stdio_fallback()))
        .await
        .expect("session starts");

    let session_new = fake.requests_by_method("session/new");
    let entry = session_new[0]
        .get("params")
        .and_then(|params| params.get("mcpServers"))
        .and_then(Value::as_array)
        .and_then(|servers| {
            servers.iter().find(|entry| entry.get("name").and_then(Value::as_str) == Some("atlas"))
        })
        .expect("mediated entry forwarded");
    assert_eq!(entry["_meta"]["ee"]["mcp_trust_diagnostic"], json!("grant fingerprint mismatch"));
    assert!(entry["_meta"]["ee"].get("mcp_trust").is_none());
    host.connection.close().await;
    fake.join(TEST_TIMEOUT).await;
}
