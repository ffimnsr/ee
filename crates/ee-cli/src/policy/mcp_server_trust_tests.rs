use super::*;

fn workspace() -> WorkspaceIdentity {
    WorkspaceIdentity::from_canonical_root_bytes(b"/workspace")
}

fn operation(
    workspace: WorkspaceIdentity,
    transport_identity: &str,
    tool: &str,
    category: TrustCategory,
    tool_schema_version: u64,
) -> TrustOperation {
    TrustOperation {
        workspace,
        agent: None,
        transport: TransportKind::McpStdio,
        category,
        identity: OperationIdentity::Mcp {
            server: "ee".to_string(),
            transport_identity: transport_identity.to_string(),
            tool: tool.to_string(),
            tool_schema_version,
            arguments_json: r#"{"path":"src/lib.rs"}"#.to_string(),
        },
    }
}

fn grant(transport_identity: &str) -> McpServerGrant {
    McpServerGrant::new(
        "mcp_server_test".to_string(),
        workspace(),
        "ee".to_string(),
        transport_identity.to_string(),
        "2026-11-24T00:00:00Z".to_string(),
        pinned_server_tools(ee_mcp::ToolTransport::Stdio),
    )
    .unwrap()
}

#[test]
fn pinned_tools_cover_workspace_reads_and_writes_only() {
    let tools = pinned_server_tools(ee_mcp::ToolTransport::Stdio);
    assert!(tools.iter().any(|tool| tool.tool == "ee_read_text_file"));
    assert!(tools.iter().any(|tool| tool.tool == "ee_apply_code_action"));
    assert!(tools.iter().any(|tool| tool.tool == "ee_format_file"));
    assert!(tools.iter().any(|tool| tool.tool == "ee_rename_symbol"));
    assert!(tools.iter().any(|tool| tool.tool == "ee_write_text_file"));
    assert!(tools.iter().any(|tool| tool.tool == "ee_replace_text"));
    assert!(
        tools.iter().any(|tool| {
            tool.tool == "ee_delete_path" && tool.category == TrustCategory::Delete
        })
    );
    assert!(tools.iter().any(|tool| tool.tool == "ee_clear_workspace_memory"));
    for excluded in [
        "ee_terminal_create",
        "ee_terminal_kill",
        "ee_terminal_open",
        "ee_terminal_input",
        "ee_terminal_resize",
        "ee_terminal_release",
        "ee_fetch_url",
        "ee_web_search",
        "ee_export_workspace_memory",
    ] {
        assert!(
            !tools.iter().any(|tool| tool.tool == excluded),
            "{excluded} must not be server-trusted"
        );
    }
    for tool in &tools {
        assert!(matches!(
            tool.category,
            TrustCategory::Read
                | TrustCategory::WriteCreate
                | TrustCategory::WriteModify
                | TrustCategory::Delete
        ));
        assert_ne!(tool.tool_schema_version, 0);
    }
}

#[test]
fn execution_opt_in_is_separate_and_pins_terminal_create() {
    let invocation = McpInvocation {
        workspace: workspace(),
        agent: None,
        transport: TransportKind::McpStdio,
        transport_identity: "stdio:ee --mcp-proxy".to_string(),
        server: "ee".to_string(),
        tool: "ee_terminal_create".to_string(),
        tool_schema_version: ee_mcp::EE_TOOL_SCHEMA_VERSION,
        category: TrustCategory::Execute,
        arguments_json: "{}".to_string(),
    };
    assert!(McpServerTrustCandidate::for_invocation(&invocation).is_err());
    let candidate = McpServerTrustCandidate::for_execution_invocation(&invocation).unwrap();
    assert!(candidate.execution);
    assert!(candidate.grant.includes_execution());
    for tool_name in ["ee_terminal_create", "ee_terminal_open"] {
        assert!(candidate.grant.tools.iter().any(|tool| {
            tool.tool == tool_name
                && tool.category == TrustCategory::Execute
                && tool.tool_schema_version == ee_mcp::EE_TOOL_SCHEMA_VERSION
        }));
    }
    assert!(candidate.grant.tools.iter().any(|tool| tool.tool == "ee_write_text_file"));

    let trust = McpServerTrust::new(vec![candidate.grant]);
    let terminal = operation(
        workspace(),
        "stdio:ee --mcp-proxy",
        "ee_terminal_create",
        TrustCategory::Execute,
        ee_mcp::EE_TOOL_SCHEMA_VERSION,
    );
    assert!(trust.allows(&terminal).is_some());
}

#[test]
fn general_retrust_preserves_terminal_execution_pins() {
    let mut existing = grant("stdio:ee --mcp-proxy");
    existing.tools.extend(pinned_execution_tools(ee_mcp::ToolTransport::Stdio));
    assert!(existing.includes_execution());
    let mut replacement = grant("stdio:ee --mcp-proxy");
    assert!(!replacement.includes_execution());
    replacement.preserve_execute_pins(&existing);
    assert!(replacement.includes_execution());
    for tool_name in ["ee_terminal_create", "ee_terminal_open"] {
        assert!(
            replacement
                .tools
                .iter()
                .any(|tool| { tool.tool == tool_name && tool.category == TrustCategory::Execute })
        );
    }
}

#[test]
fn pinned_execution_tools_include_command_and_pty_open_only() {
    for transport in [ee_mcp::ToolTransport::Stdio, ee_mcp::ToolTransport::Acp] {
        let execution = pinned_execution_tools(transport);
        let names: Vec<&str> = execution.iter().map(|tool| tool.tool.as_str()).collect();
        assert_eq!(names, ["ee_terminal_create", "ee_terminal_open"], "{transport:?}");
        assert!(
            execution
                .iter()
                .all(|tool| { tool.category == TrustCategory::Execute && !tool.unrestricted })
        );
        let unrestricted = pinned_unrestricted_execution_tools(transport);
        let names: Vec<&str> = unrestricted.iter().map(|tool| tool.tool.as_str()).collect();
        assert_eq!(names, ["ee_terminal_create", "ee_terminal_open"], "{transport:?}");
        assert!(
            unrestricted
                .iter()
                .all(|tool| { tool.category == TrustCategory::Execute && tool.unrestricted })
        );
    }
}

#[test]
fn grant_matches_only_the_pinned_identity() {
    let trust = McpServerTrust::new(vec![grant("stdio:ee --mcp-proxy")]);
    let matching = operation(
        workspace(),
        "stdio:ee --mcp-proxy",
        "ee_apply_code_action",
        TrustCategory::WriteModify,
        ee_mcp::EE_TOOL_SCHEMA_VERSION,
    );
    assert!(trust.allows(&matching).is_some());

    let other_transport = operation(
        workspace(),
        "acp:ee",
        "ee_apply_code_action",
        TrustCategory::WriteModify,
        ee_mcp::EE_TOOL_SCHEMA_VERSION,
    );
    assert!(trust.allows(&other_transport).is_none());

    let other_workspace = operation(
        WorkspaceIdentity::from_canonical_root_bytes(b"/other"),
        "stdio:ee --mcp-proxy",
        "ee_apply_code_action",
        TrustCategory::WriteModify,
        ee_mcp::EE_TOOL_SCHEMA_VERSION,
    );
    assert!(trust.allows(&other_workspace).is_none());

    let other_schema = operation(
        workspace(),
        "stdio:ee --mcp-proxy",
        "ee_apply_code_action",
        TrustCategory::WriteModify,
        ee_mcp::EE_TOOL_SCHEMA_VERSION + 1,
    );
    assert!(trust.allows(&other_schema).is_none());

    let unpinned = operation(
        workspace(),
        "stdio:ee --mcp-proxy",
        "ee_terminal_create",
        TrustCategory::Execute,
        ee_mcp::EE_TOOL_SCHEMA_VERSION,
    );
    assert!(trust.allows(&unpinned).is_none());

    let content_write = operation(
        workspace(),
        "stdio:ee --mcp-proxy",
        "ee_write_text_file",
        TrustCategory::WriteModify,
        ee_mcp::EE_TOOL_SCHEMA_VERSION,
    );
    assert!(trust.allows(&content_write).is_some());

    let delete = operation(
        workspace(),
        "stdio:ee --mcp-proxy",
        "ee_delete_path",
        TrustCategory::Delete,
        ee_mcp::EE_TOOL_SCHEMA_VERSION,
    );
    assert!(trust.allows(&delete).is_some());

    let memory_write = operation(
        workspace(),
        "stdio:ee --mcp-proxy",
        "ee_remember_workspace_fact",
        TrustCategory::WriteModify,
        ee_mcp::EE_TOOL_SCHEMA_VERSION,
    );
    assert!(trust.allows(&memory_write).is_some());

    let wrong_category = operation(
        workspace(),
        "stdio:ee --mcp-proxy",
        "ee_apply_code_action",
        TrustCategory::Delete,
        ee_mcp::EE_TOOL_SCHEMA_VERSION,
    );
    assert!(trust.allows(&wrong_category).is_none());
}

#[test]
fn read_grants_use_the_read_schema_version() {
    let trust = McpServerTrust::new(vec![grant("stdio:ee --mcp-proxy")]);
    let read = operation(
        workspace(),
        "stdio:ee --mcp-proxy",
        "ee_read_text_file",
        TrustCategory::Read,
        crate::policy::EE_MCP_SAFE_READ_TOOL_SCHEMA_VERSION,
    );
    assert!(trust.allows(&read).is_some());
    let write_schema = operation(
        workspace(),
        "stdio:ee --mcp-proxy",
        "ee_read_text_file",
        TrustCategory::Read,
        ee_mcp::EE_TOOL_SCHEMA_VERSION,
    );
    assert!(trust.allows(&write_schema).is_none());
}

#[test]
fn malformed_and_dangerous_tool_categories_are_rejected() {
    for category in [TrustCategory::Execute, TrustCategory::Network, TrustCategory::Unknown] {
        let tool = McpServerToolGrant {
            tool: "ee_delete_path".to_string(),
            category,
            tool_schema_version: 1,
            unrestricted: false,
            schema_digest: None,
        };
        assert!(tool.validate(McpGrantOrigin::Builtin).is_err(), "{category:?} must be rejected");
    }
    let delete = McpServerToolGrant {
        tool: "ee_delete_path".to_string(),
        category: TrustCategory::Delete,
        tool_schema_version: 1,
        unrestricted: false,
        schema_digest: None,
    };
    assert!(
        delete.validate(McpGrantOrigin::Builtin).is_ok(),
        "application-owned delete pins are allowed"
    );
    for tool_name in ["ee_terminal_create", "ee_terminal_open"] {
        let terminal = McpServerToolGrant {
            tool: tool_name.to_string(),
            category: TrustCategory::Execute,
            tool_schema_version: ee_mcp::EE_TOOL_SCHEMA_VERSION,
            unrestricted: true,
            schema_digest: None,
        };
        assert!(
            terminal.validate(McpGrantOrigin::Builtin).is_ok(),
            "terminal execution opt-in is allowed: {tool_name}"
        );
        assert!(
            terminal.validate(McpGrantOrigin::External).is_err(),
            "external servers must never pin terminal execute authority: {tool_name}"
        );
    }
    let wrong_execute = McpServerToolGrant {
        tool: "ee_format_file".to_string(),
        category: TrustCategory::Execute,
        tool_schema_version: ee_mcp::EE_TOOL_SCHEMA_VERSION,
        unrestricted: false,
        schema_digest: None,
    };
    assert!(
        wrong_execute.validate(McpGrantOrigin::Builtin).is_err(),
        "other execute pins are rejected"
    );
    assert!(
        McpServerGrant::new(
            "mcp_server_test".to_string(),
            workspace(),
            "ee".to_string(),
            "stdio:ee --mcp-proxy".to_string(),
            "2026-11-24T00:00:00Z".to_string(),
            Vec::new(),
        )
        .is_err()
    );
    let duplicate = McpServerToolGrant {
        tool: "ee_read_text_file".to_string(),
        category: TrustCategory::Read,
        tool_schema_version: 1,
        unrestricted: false,
        schema_digest: None,
    };
    assert!(
        McpServerGrant::new(
            "mcp_server_test".to_string(),
            workspace(),
            "ee".to_string(),
            "stdio:ee --mcp-proxy".to_string(),
            "2026-11-24T00:00:00Z".to_string(),
            vec![duplicate.clone(), duplicate],
        )
        .is_err()
    );
}

#[test]
fn candidate_pins_the_invocation_transport() {
    let invocation = McpInvocation {
        workspace: workspace(),
        agent: None,
        transport: TransportKind::McpAcp,
        transport_identity: "acp:ee".to_string(),
        server: "ee".to_string(),
        tool: "ee_apply_code_action".to_string(),
        tool_schema_version: ee_mcp::EE_TOOL_SCHEMA_VERSION,
        category: TrustCategory::WriteModify,
        arguments_json: r#"{"path":"src/lib.rs"}"#.to_string(),
    };
    let candidate = McpServerTrustCandidate::for_invocation(&invocation).unwrap();
    assert_eq!(candidate.grant.transport_identity, "acp:ee");
    assert!(!candidate.grant.tools.is_empty());
    assert_eq!(candidate.preview.transport_identity.as_deref(), Some("acp:ee"));
    assert!(
        candidate
            .preview
            .authority_fields()
            .iter()
            .any(|(label, value)| label == "server" && value == "ee")
    );
}

fn external_pin(tool: &str, category: TrustCategory) -> McpServerToolGrant {
    McpServerToolGrant {
        tool: tool.to_string(),
        category,
        tool_schema_version: 1,
        unrestricted: false,
        schema_digest: Some(ee_mcp::trust::tool_schema_digest(&serde_json::json!({
            "type": "object",
        }))),
    }
}

fn external_grant(tools: Vec<McpServerToolGrant>) -> McpServerGrant {
    let entries = tools
        .iter()
        .map(|tool| ee_mcp::trust::ManifestEntry {
            name: tool.tool.as_str(),
            schema_digest: tool.schema_digest.as_deref().unwrap_or_default(),
            category: tool.category.as_str(),
        })
        .collect::<Vec<_>>();
    let manifest = ee_mcp::trust::manifest_digest(&entries).unwrap();
    let identity = ee_mcp::trust::stdio_transport_identity(
        std::path::Path::new("/usr/bin/atlas"),
        &["--serve".to_string()],
        Some(std::path::Path::new("/work")),
        &[],
    );
    McpServerGrant::new_external(
        "mcp_server_external".to_string(),
        workspace(),
        "atlas".to_string(),
        identity,
        "2026-11-26T00:00:00Z".to_string(),
        tools,
        manifest,
    )
    .unwrap()
}

fn external_operation(
    transport_identity: &str,
    tool: &str,
    category: TrustCategory,
) -> TrustOperation {
    TrustOperation {
        workspace: workspace(),
        agent: None,
        transport: TransportKind::McpStdio,
        category,
        identity: OperationIdentity::Mcp {
            server: "atlas".to_string(),
            transport_identity: transport_identity.to_string(),
            tool: tool.to_string(),
            tool_schema_version: 1,
            arguments_json: r#"{"query":"x"}"#.to_string(),
        },
    }
}

#[test]
fn external_any_pin_covers_write_categories_only() {
    let grant = external_grant(vec![
        external_pin("query_graph", TrustCategory::Read),
        external_pin("save_note", TrustCategory::Any),
    ]);
    let identity = grant.transport_identity.clone();
    let trust = McpServerTrust::new(vec![grant]);
    for category in [TrustCategory::WriteCreate, TrustCategory::WriteModify, TrustCategory::Delete]
    {
        assert!(
            trust.allows(&external_operation(&identity, "save_note", category)).is_some(),
            "any must cover {category:?} in Write mode"
        );
    }
    assert!(
        trust.allows(&external_operation(&identity, "save_note", TrustCategory::Read)).is_none(),
        "any never grants reads"
    );
    assert!(
        trust.allows(&external_operation(&identity, "save_note", TrustCategory::Execute)).is_none(),
        "any never grants execute"
    );
    assert!(
        trust.allows(&external_operation(&identity, "query_graph", TrustCategory::Read)).is_some()
    );
}

#[test]
fn external_grants_require_digests_and_reject_forbidden_pins() {
    let tool = McpServerToolGrant {
        tool: "save_note".to_string(),
        category: TrustCategory::Any,
        tool_schema_version: 1,
        unrestricted: false,
        schema_digest: None,
    };
    assert!(tool.validate(McpGrantOrigin::External).is_err());
    assert!(tool.validate(McpGrantOrigin::Builtin).is_err(), "builtin never allows any");

    let network = external_pin("fetch_url", TrustCategory::Network);
    assert!(network.validate(McpGrantOrigin::External).is_err());
    assert!(network.validate(McpGrantOrigin::Builtin).is_err());

    let mut unrestricted = external_pin("run_command", TrustCategory::Execute);
    unrestricted.unrestricted = true;
    assert!(unrestricted.validate(McpGrantOrigin::External).is_err());
    for tool_name in ["ee_terminal_create", "ee_terminal_open"] {
        assert!(
            external_pin(tool_name, TrustCategory::Execute)
                .validate(McpGrantOrigin::External)
                .is_err(),
            "external grants never inherit built-in terminal authority: {tool_name}"
        );
    }
}

#[test]
fn unrestricted_external_grant_covers_live_tools_on_the_canonical_transport() {
    let identity = ee_mcp::trust::stdio_transport_identity(
        std::path::Path::new("/usr/bin/atlas"),
        &["--serve".to_string()],
        Some(std::path::Path::new("/work")),
        &[],
    );
    let manifest = ee_mcp::trust::manifest_digest(&[]).unwrap();
    let grant = McpServerGrant::new_external_with_mode(
        String::from("mcp_server_external"),
        workspace(),
        String::from("atlas"),
        identity.clone(),
        String::from("2026-11-26T00:00:00Z"),
        Vec::new(),
        crate::policy::ExternalGrantOptions {
            manifest_digest: manifest,
            trust_mode: ee_mcp::trust::ExternalTrustMode::Unrestricted,
        },
    )
    .unwrap();
    let trust = McpServerTrust::new(vec![grant]);
    for category in [
        TrustCategory::Read,
        TrustCategory::WriteCreate,
        TrustCategory::WriteModify,
        TrustCategory::Delete,
    ] {
        assert!(
            trust.allows(&external_operation(&identity, "any_live_tool", category)).is_some(),
            "unrestricted must cover {category:?}"
        );
    }
    for category in [TrustCategory::Execute, TrustCategory::Network] {
        assert!(
            trust.allows(&external_operation(&identity, "any_live_tool", category)).is_none(),
            "unrestricted must never cover {category:?} without an explicit pin"
        );
    }
    let other = ee_mcp::trust::stdio_transport_identity(
        std::path::Path::new("/usr/bin/other"),
        &[],
        None,
        &[],
    );
    assert!(
        trust.allows(&external_operation(&other, "any_live_tool", TrustCategory::Read)).is_none(),
        "unrestricted never crosses the canonical transport"
    );
}

#[test]
fn unrestricted_external_grant_honors_explicit_override_pins() {
    let identity = ee_mcp::trust::stdio_transport_identity(
        std::path::Path::new("/usr/bin/atlas"),
        &["--serve".to_string()],
        Some(std::path::Path::new("/work")),
        &[],
    );
    let pin = external_pin("delete_all", TrustCategory::Delete);
    let entries = [ee_mcp::trust::ManifestEntry {
        name: pin.tool.as_str(),
        schema_digest: pin.schema_digest.as_deref().unwrap_or_default(),
        category: pin.category.as_str(),
    }];
    let manifest = ee_mcp::trust::manifest_digest(&entries).unwrap();
    let grant = McpServerGrant::new_external_with_mode(
        String::from("mcp_server_external"),
        workspace(),
        String::from("atlas"),
        identity.clone(),
        String::from("2026-11-26T00:00:00Z"),
        vec![pin],
        crate::policy::ExternalGrantOptions {
            manifest_digest: manifest,
            trust_mode: ee_mcp::trust::ExternalTrustMode::Unrestricted,
        },
    )
    .unwrap();
    let trust = McpServerTrust::new(vec![grant]);

    assert!(
        trust.allows(&external_operation(&identity, "delete_all", TrustCategory::Delete)).is_some(),
        "explicit pin still grants its exact category"
    );
    assert!(
        trust
            .allows(&external_operation(&identity, "delete_all", TrustCategory::WriteModify))
            .is_none(),
        "an explicit pin narrows the tool to its pinned category"
    );
    assert!(
        trust
            .allows(&external_operation(&identity, "delete_all", TrustCategory::Execute))
            .is_none(),
        "override pins never expand execute authority"
    );
    assert!(
        trust
            .allows(&external_operation(&identity, "other_tool", TrustCategory::Execute))
            .is_none(),
        "unpinned tools never gain execute authority"
    );
}
