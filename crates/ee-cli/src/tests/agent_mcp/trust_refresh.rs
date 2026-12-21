//! Live session MCP trust refresh after host trust/config changes.

use super::*;

#[test]
fn mcp_reload_refreshes_live_session_trust_without_replay() {
    let script = base_agent_script().wait_for("session/resume").respond(json!({}));
    let (mut app, temp, fake) = mcp_app(script, true, false);
    open_pane_and_wait_ready(&mut app);

    let initial = fake.agent().requests_by_method("session/new");
    let initial_servers =
        initial[0]["params"]["mcpServers"].as_array().cloned().expect("initial mcpServers");
    let initial_tools = initial_servers
        .iter()
        .find(|entry| entry.get("name").and_then(Value::as_str) == Some("tools"))
        .expect("tools server forwarded");
    assert!(
        initial_tools.get("_meta").and_then(|meta| meta.get("ee")).is_none(),
        "untrusted session start has no forwarded trust: {initial_tools}"
    );

    let resolved = app.resolve_mcp_servers();
    let server = resolved.iter().find(|server| server.id == "tools").expect("tools resolved");
    let state = temp.path().join(".ee-test-trusted-state");
    let store = crate::mcp_trust::McpTrustStore::at(&state, temp.path()).expect("trust store");
    let grant = crate::policy::McpServerGrant::new_external_with_mode(
        String::from("mcp_server_tools"),
        *store.workspace(),
        server.id.clone(),
        crate::mcp_resolver::external_transport_identity(server),
        String::from("2026-12-21T00:00:00Z"),
        Vec::new(),
        crate::policy::ExternalGrantOptions {
            manifest_digest: ee_mcp::trust::manifest_digest(&[]).unwrap(),
            trust_mode: ee_mcp::trust::ExternalTrustMode::Unrestricted,
        },
    )
    .expect("external grant");
    store.add_grant(grant).expect("grant stored");

    let messages_before = app.agents.threads[0]
        .transcript
        .iter()
        .filter(|item| matches!(item, crate::app::TranscriptItem::Message { .. }))
        .count();
    let (reply_tx, reply_rx) = mpsc::channel();
    app.agents.mcp.pending_trust = Some((String::from("tools"), true, reply_rx));
    reply_tx
        .send(Ok(crate::mcp_trust::ExternalTrustReport {
            server: String::from("tools"),
            transport: String::from("stdio"),
            fingerprint: crate::mcp_resolver::external_transport_identity(server),
            trusted: true,
            transport_matches: true,
            mode: ee_mcp::trust::ExternalTrustMode::Unrestricted,
            pinned_manifest: None,
            pinned_tools: 0,
            added: Vec::new(),
            removed: Vec::new(),
            changed: Vec::new(),
            categories: String::from("read=0 write=0 delete=0 any=0"),
        }))
        .expect("trust reply sent");
    app.pump_agents();
    wait_until(&mut app, "live MCP refresh applied", |app| {
        app.agents.pending_session_mcp_refreshes.is_empty()
            && !fake.agent().requests_by_method("session/resume").is_empty()
    });

    let resumes = fake.agent().requests_by_method("session/resume");
    let servers =
        resumes[0]["params"]["mcpServers"].as_array().cloned().expect("resume mcpServers");
    let refreshed = servers
        .iter()
        .find(|entry| entry.get("name").and_then(Value::as_str) == Some("tools"))
        .expect("tools server refreshed");
    let manifest = refreshed
        .get("_meta")
        .and_then(|meta| meta.get("ee"))
        .and_then(|ee| ee.get("mcp_trust"))
        .expect("trust manifest forwarded on live refresh");
    assert_eq!(manifest["server"], json!("tools"));
    assert_eq!(manifest["trust_mode"], json!("unrestricted"));
    assert!(fake.agent().requests_by_method("session/load").is_empty(), "refresh must not replay");
    assert_eq!(app.agents.threads.len(), 1, "refresh keeps the existing thread");
    assert_eq!(app.agents.threads[0].state, ThreadUiState::Ready);
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|message| message.contains("mcp tools re-trusted")),
        "trust grant status preserved: {:?}",
        app.backend.status_message
    );
    let messages_after = app.agents.threads[0]
        .transcript
        .iter()
        .filter(|item| matches!(item, crate::app::TranscriptItem::Message { .. }))
        .count();
    assert_eq!(messages_after, messages_before, "refresh must not replay transcript messages");
    assert!(
        !app.agents.threads[0].transcript.iter().any(|item| matches!(
            item,
            crate::app::TranscriptItem::System { text, .. } if text == "session reconnected"
        )),
        "refresh must not perform a visible reconnect"
    );
}
