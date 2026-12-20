use super::*;
use crate::policy::pinned_unrestricted_execution_tools;
use crate::policy::{
    TrustCategory, generate_mcp_server_grant_id, pinned_execution_tools, pinned_server_tools,
};
use std::fs;

fn workspace_root(base: &Path, name: &str) -> PathBuf {
    let root = base.join(name);
    fs::create_dir_all(&root).expect("workspace dir");
    root
}

fn grant(workspace: WorkspaceIdentity, transport: &str) -> McpServerGrant {
    let tool_transport = match transport {
        "acp:ee" => ee_mcp::ToolTransport::Acp,
        _ => ee_mcp::ToolTransport::Stdio,
    };
    McpServerGrant::new(
        generate_mcp_server_grant_id(),
        workspace,
        "ee".to_string(),
        transport.to_string(),
        crate::policy::mcp_server_trust::granted_at_now(),
        pinned_server_tools(tool_transport),
    )
    .unwrap()
}

#[test]
fn round_trip_and_missing_document_is_empty() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = McpTrustStore::at(&base, &root).unwrap();
    assert!(store.load().unwrap().is_empty());

    let first = grant(*store.workspace(), "stdio:ee --mcp-proxy");
    store.add_grant(first).unwrap();
    let loaded = store.load().unwrap();
    assert_eq!(loaded.grants().len(), 1);
    assert_eq!(loaded.grants()[0].server, "ee");
    assert_eq!(loaded.grants()[0].transport_identity, "stdio:ee --mcp-proxy");
    assert!(!loaded.grants()[0].tools.is_empty());
}

#[test]
fn grant_file_and_directory_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = McpTrustStore::at(&base, &root).unwrap();
    store.add_grant(grant(*store.workspace(), "stdio:ee --mcp-proxy")).unwrap();
    let file_mode = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
    assert_eq!(file_mode, 0o600);
    let dir_mode =
        fs::metadata(store.path().parent().unwrap()).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
}

#[test]
fn identity_mismatch_and_malformed_documents_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let other = workspace_root(temp.path(), "other");
    let base = temp.path().join("state");
    let store = McpTrustStore::at(&base, &root).unwrap();
    store.add_grant(grant(*store.workspace(), "stdio:ee --mcp-proxy")).unwrap();
    let text = fs::read_to_string(store.path()).unwrap();

    let foreign_workspace = *McpTrustStore::at(&base, &other).unwrap().workspace();
    fs::write(
        store.path(),
        text.replace(&store.workspace().as_string(), &foreign_workspace.as_string()),
    )
    .unwrap();
    assert!(matches!(store.load(), Err(TrustStoreError::IdentityMismatch)));

    fs::write(store.path(), b"not a trust document").unwrap();
    assert!(matches!(store.load(), Err(TrustStoreError::ParseFailure(_))));
}

#[cfg(unix)]
#[test]
fn non_owner_only_documents_are_rejected() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = McpTrustStore::at(&base, &root).unwrap();
    store.add_grant(grant(*store.workspace(), "stdio:ee --mcp-proxy")).unwrap();
    fs::set_permissions(store.path(), fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(store.load(), Err(TrustStoreError::PermissionFailure(_))));
}

#[test]
fn builtin_retrust_drops_legacy_execute_pins() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = McpTrustStore::at(&base, &root).unwrap();
    let workspace = *store.workspace();
    let id = "mcp_server_exec".to_string();
    let mut tools = pinned_server_tools(ee_mcp::ToolTransport::Stdio);
    tools.extend(pinned_execution_tools(ee_mcp::ToolTransport::Stdio));
    let execution = McpServerGrant::new(
        id.clone(),
        workspace,
        "ee".to_string(),
        "stdio:ee --mcp-proxy".to_string(),
        crate::policy::mcp_server_trust::granted_at_now(),
        tools,
    )
    .unwrap();
    // Seed a legacy document directly: add_grant is the current write path
    // and intentionally drops builtin execute pins.
    store.save(&McpServerTrust::new(vec![execution])).unwrap();
    assert!(store.load().unwrap().grants()[0].includes_execution());

    // Re-trusting from a general prompt drops the legacy terminal pin: the
    // workspace terminal grant is the only terminal authority.
    store.add_grant(grant(workspace, "stdio:ee --mcp-proxy")).unwrap();
    assert!(!store.load().unwrap().grants()[0].includes_execution());

    assert_eq!(store.revoke_execute("ee", "stdio:ee --mcp-proxy").unwrap(), 0);
    let loaded = store.load().unwrap();
    assert_eq!(loaded.grants().len(), 1);
    assert!(!loaded.grants()[0].tools.is_empty());
}

#[test]
fn unrestricted_execution_round_trips_until_plain_retrust_drops_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = McpTrustStore::at(&base, &root).unwrap();
    let workspace = *store.workspace();
    let mut tools = pinned_server_tools(ee_mcp::ToolTransport::Stdio);
    tools.extend(pinned_unrestricted_execution_tools(ee_mcp::ToolTransport::Stdio));
    let unrestricted = McpServerGrant::new(
        String::from("mcp_server_yolo"),
        workspace,
        String::from("ee"),
        String::from("stdio:ee --mcp-proxy"),
        crate::policy::mcp_server_trust::granted_at_now(),
        tools,
    )
    .unwrap();
    store.save(&McpServerTrust::new(vec![unrestricted])).unwrap();
    let loaded = store.load().unwrap();
    assert!(loaded.grants()[0].includes_execution());
    assert!(loaded.grants()[0].includes_unrestricted_execution());
    assert!(fs::read_to_string(store.path()).unwrap().contains("unrestricted = true"));

    // Plain re-trust drops the legacy yolo pin.
    store.add_grant(grant(workspace, "stdio:ee --mcp-proxy")).unwrap();
    let loaded = store.load().unwrap();
    assert!(!loaded.grants()[0].includes_execution());
    assert!(!loaded.grants()[0].includes_unrestricted_execution());

    assert_eq!(store.revoke_execute("ee", "stdio:ee --mcp-proxy").unwrap(), 0);
}

#[test]
fn schema_v1_tools_without_unrestricted_load_as_simple() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = McpTrustStore::at(&base, &root).unwrap();
    let mut tools = pinned_server_tools(ee_mcp::ToolTransport::Stdio);
    tools.extend(pinned_execution_tools(ee_mcp::ToolTransport::Stdio));
    store
        .add_grant(
            McpServerGrant::new(
                String::from("mcp_server_v1"),
                *store.workspace(),
                String::from("ee"),
                String::from("stdio:ee --mcp-proxy"),
                crate::policy::mcp_server_trust::granted_at_now(),
                tools,
            )
            .unwrap(),
        )
        .unwrap();
    let legacy = fs::read_to_string(store.path())
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("unrestricted ="))
        .collect::<Vec<_>>()
        .join("\n")
        .replace("schema_version = 3", "schema_version = 1");
    fs::write(store.path(), legacy).unwrap();
    let loaded = store.load().unwrap();
    assert!(loaded.grants()[0].includes_execution());
    assert!(!loaded.grants()[0].includes_unrestricted_execution());
}

#[test]
fn replace_and_revoke_are_scoped_to_server_transport() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = McpTrustStore::at(&base, &root).unwrap();
    let workspace = *store.workspace();
    store.add_grant(grant(workspace, "stdio:ee --mcp-proxy")).unwrap();
    store.add_grant(grant(workspace, "acp:ee")).unwrap();
    assert_eq!(store.load().unwrap().grants().len(), 2);

    // Re-granting one transport replaces that grant without duplicating it.
    store.add_grant(grant(workspace, "stdio:ee --mcp-proxy")).unwrap();
    assert_eq!(store.load().unwrap().grants().len(), 2);

    assert_eq!(store.revoke("ee", Some("stdio:ee --mcp-proxy")).unwrap(), 1);
    assert_eq!(store.load().unwrap().grants().len(), 1);
    let remaining = store.load().unwrap().grants()[0].id.clone();
    assert_eq!(store.revoke_id(&remaining).unwrap(), 1);
    assert!(store.load().unwrap().is_empty());

    // `/permissions reset` clears the whole document.
    store.add_grant(grant(workspace, "stdio:ee --mcp-proxy")).unwrap();
    store.clear().unwrap();
    assert!(store.load().unwrap().is_empty());
}

#[test]
fn duplicate_grant_ids_are_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = McpTrustStore::at(&base, &root).unwrap();
    let workspace = *store.workspace();
    let mut first = grant(workspace, "stdio:ee --mcp-proxy");
    first.id = "mcp_server_dup".to_string();
    let mut second = grant(workspace, "acp:ee");
    second.id = "mcp_server_dup".to_string();
    let section = mcp_section_value(&McpServerTrust::new(vec![first, second])).unwrap();
    assert!(matches!(
        parse_mcp_section(&section, workspace),
        Err(TrustStoreError::ValidationFailure(_))
    ));
}

#[test]
fn missing_trust_mode_loads_as_pinned_and_unrestricted_replacement_drops_execute_pins() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = McpTrustStore::at(&base, &root).unwrap();
    let workspace = *store.workspace();

    // Backward compatibility: a document that predates `trust_mode` loads as
    // exact pins, never unrestricted.
    let legacy = external_grant(workspace, external_tools());
    store.add_grant(legacy).unwrap();
    let text = fs::read_to_string(store.path())
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("trust_mode =") && !line.starts_with("mode ="))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(store.path(), text).unwrap();
    let loaded = store.load().unwrap();
    assert_eq!(loaded.grants()[0].trust_mode, ee_mcp::trust::ExternalTrustMode::Pinned);

    // An Unrestricted replacement must not resurrect execute pins that the
    // caller omitted (they were silently carried over before).
    let identity = loaded.grants()[0].transport_identity.clone();
    let execute_pin = McpServerToolGrant {
        tool: "run_command".to_string(),
        category: TrustCategory::Execute,
        tool_schema_version: 1,
        unrestricted: false,
        schema_digest: Some(ee_mcp::trust::tool_schema_digest(&serde_json::json!({}))),
    };
    let entries = [ee_mcp::trust::ManifestEntry {
        name: execute_pin.tool.as_str(),
        schema_digest: execute_pin.schema_digest.as_deref().unwrap_or_default(),
        category: execute_pin.category.as_str(),
    }];
    let execute_manifest = ee_mcp::trust::manifest_digest(&entries).unwrap();
    store
        .save(&McpServerTrust::new(vec![
            McpServerGrant::new_external(
                String::from("mcp_server_external"),
                workspace,
                String::from("atlas"),
                identity.clone(),
                crate::policy::mcp_server_trust::granted_at_now(),
                vec![execute_pin],
                execute_manifest,
            )
            .unwrap(),
        ]))
        .unwrap();
    assert!(store.load().unwrap().grants()[0].includes_execution());

    let unrestricted = McpServerGrant::new_external_with_mode(
        String::from("mcp_server_external"),
        workspace,
        String::from("atlas"),
        identity,
        crate::policy::mcp_server_trust::granted_at_now(),
        Vec::new(),
        crate::policy::ExternalGrantOptions {
            manifest_digest: ee_mcp::trust::manifest_digest(&[]).unwrap(),
            trust_mode: ee_mcp::trust::ExternalTrustMode::Unrestricted,
        },
    )
    .unwrap();
    store.add_grant(unrestricted).unwrap();
    let loaded = store.load().unwrap();
    assert_eq!(loaded.grants()[0].trust_mode, ee_mcp::trust::ExternalTrustMode::Unrestricted);
    assert!(
        loaded.grants()[0].tools.is_empty(),
        "unrestricted replacement must not resurrect execute pins"
    );
}

#[test]
fn external_grants_reject_more_than_the_manifest_tool_cap() {
    let workspace = WorkspaceIdentity::from_canonical_root_bytes(b"/workspace");
    let schema = ee_mcp::trust::tool_schema_digest(&serde_json::json!({}));
    let tools = (0..=ee_mcp::trust::MAX_MANIFEST_TOOLS)
        .map(|index| McpServerToolGrant {
            tool: format!("tool_{index}"),
            category: TrustCategory::Read,
            tool_schema_version: 1,
            unrestricted: false,
            schema_digest: Some(schema.clone()),
        })
        .collect::<Vec<_>>();
    let identity = ee_mcp::trust::stdio_transport_identity(Path::new("/bin/srv"), &[], None, &[]);
    let digest = ee_mcp::trust::tool_schema_digest(&serde_json::json!({}));
    assert!(
        McpServerGrant::new_external(
            "mcp_server_external".to_string(),
            workspace,
            "atlas".to_string(),
            identity,
            crate::policy::mcp_server_trust::granted_at_now(),
            tools,
            digest,
        )
        .is_err()
    );
}

#[test]
fn external_revoke_variants_are_scoped_to_the_server() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = McpTrustStore::at(&base, &root).unwrap();
    let workspace = *store.workspace();
    let schema = ee_mcp::trust::tool_schema_digest(&serde_json::json!({}));
    let mut tools = external_tools();
    tools.push(McpServerToolGrant {
        tool: "run_command".to_string(),
        category: TrustCategory::Execute,
        tool_schema_version: 1,
        unrestricted: false,
        schema_digest: Some(schema),
    });
    store.add_grant(external_grant(workspace, tools)).unwrap();
    store.add_grant(grant(workspace, "stdio:ee --mcp-proxy")).unwrap();

    assert_eq!(store.revoke_execute_server("atlas").unwrap(), 1);
    let loaded = store.load().unwrap();
    let atlas = loaded.grants().iter().find(|grant| grant.server == "atlas").unwrap();
    assert!(!atlas.includes_execution());
    assert!(!atlas.tools.is_empty(), "non-execute pins survive");
    assert!(loaded.grants().iter().any(|grant| grant.server == "ee"));

    assert_eq!(store.revoke("atlas", None).unwrap(), 1);
    let loaded = store.load().unwrap();
    assert!(!loaded.grants().iter().any(|grant| grant.server == "atlas"));
    assert!(loaded.grants().iter().any(|grant| grant.server == "ee"));
}

#[test]
fn documents_with_execute_tools_are_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = McpTrustStore::at(&base, &root).unwrap();
    store.add_grant(grant(*store.workspace(), "stdio:ee --mcp-proxy")).unwrap();
    let mut text = fs::read_to_string(store.path()).unwrap();
    text = text.replace("category = \"read\"", "category = \"execute\"");
    fs::write(store.path(), text).unwrap();
    assert!(matches!(store.load(), Err(TrustStoreError::ValidationFailure(_))));
}

fn external_tools() -> Vec<McpServerToolGrant> {
    let schema = ee_mcp::trust::tool_schema_digest(&serde_json::json!({
        "type": "object",
        "properties": { "query": { "type": "string" } },
    }));
    vec![
        McpServerToolGrant {
            tool: "query_graph".to_string(),
            category: TrustCategory::Read,
            tool_schema_version: 1,
            unrestricted: false,
            schema_digest: Some(schema.clone()),
        },
        McpServerToolGrant {
            tool: "save_note".to_string(),
            category: TrustCategory::Any,
            tool_schema_version: 1,
            unrestricted: false,
            schema_digest: Some(schema),
        },
    ]
}

fn external_grant(workspace: WorkspaceIdentity, tools: Vec<McpServerToolGrant>) -> McpServerGrant {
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
        Path::new("/usr/bin/atlas"),
        &["--serve".to_string()],
        Some(Path::new("/work")),
        &["ATLAS_TOKEN".to_string()],
    );
    McpServerGrant::new_external(
        "mcp_server_external".to_string(),
        workspace,
        "atlas".to_string(),
        identity,
        crate::policy::mcp_server_trust::granted_at_now(),
        tools,
        manifest,
    )
    .unwrap()
}

#[test]
fn schema_v2_document_loads_and_saves_as_v3() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = McpTrustStore::at(&base, &root).unwrap();
    let workspace = *store.workspace();
    store.add_grant(grant(workspace, "stdio:ee --mcp-proxy")).unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("schema_version = 1"), "{text}");
    assert!(text.contains("origin = \"builtin\""), "{text}");

    // Downgrade to the pre-unification layout: a v2-style document in
    // `<base>/mcp-trust/` with no unified document.
    let legacy = format!(
        "schema_version = 2\n\n[workspace]\nidentity = \"{}\"\n\n[[servers]]\nid = \"mcp_server_x\"\nserver = \"ee\"\ntransport_identity = \"stdio:ee --mcp-proxy\"\ngranted_at = \"2026-01-01T00:00:00Z\"\ntools = [{{ tool = \"ee_read_text_file\", category = \"read\", tool_schema_version = 1 }}]\n",
        store.workspace().as_string()
    );
    fs::remove_file(store.path()).unwrap();
    let legacy_dir = base.join("mcp-trust");
    fs::create_dir_all(&legacy_dir).unwrap();
    let legacy_path = legacy_dir.join(format!("{}.toml", store.workspace().hex()));
    fs::write(&legacy_path, legacy).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&legacy_path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&legacy_dir, fs::Permissions::from_mode(0o700)).unwrap();

    let loaded = store.load().unwrap();
    assert_eq!(loaded.grants()[0].origin, McpGrantOrigin::Builtin);
    assert!(loaded.grants()[0].manifest_digest.is_none());
    assert!(!legacy_path.exists(), "legacy mcp file removed after migration");

    store.add_grant(grant(workspace, "acp:ee")).unwrap();
    let saved = fs::read_to_string(store.path()).unwrap();
    assert!(saved.contains("schema_version = 1"), "{saved}");
    assert!(saved.contains("origin = \"builtin\""), "{saved}");
}

#[test]
fn external_grant_round_trips_with_transport_and_schema_digests() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = McpTrustStore::at(&base, &root).unwrap();
    let grant = external_grant(*store.workspace(), external_tools());
    let expected_identity = grant.transport_identity.clone();
    let expected_manifest = grant.manifest_digest.clone().expect("manifest digest");
    store.add_grant(grant).unwrap();

    let loaded = store.load().unwrap();
    assert_eq!(loaded.grants().len(), 1);
    let grant = &loaded.grants()[0];
    assert_eq!(grant.origin, McpGrantOrigin::External);
    assert_eq!(grant.transport_identity, expected_identity);
    assert_eq!(grant.manifest_digest.as_deref(), Some(expected_manifest.as_str()));
    assert!(grant.transport_identity.starts_with("external-stdio:sha256:"));
    assert!(grant.tools.iter().all(|tool| tool.schema_digest.is_some()));
    assert!(grant.tools.iter().any(|tool| tool.category == TrustCategory::Any));

    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("schema_version = 1"), "{text}");
    assert!(text.contains("origin = \"external\""), "{text}");
    assert!(text.contains("schema_digest = \"sha256:"), "{text}");
    assert!(text.contains("manifest_digest = \"sha256:"), "{text}");
    assert!(!text.contains("ATLAS_TOKEN"), "env names/values never enter the store");
}

#[test]
fn external_grants_reject_network_unknown_unrestricted_and_missing_digests() {
    let workspace = WorkspaceIdentity::from_canonical_root_bytes(b"/workspace");
    for category in [TrustCategory::Network, TrustCategory::Unknown] {
        let tools = vec![McpServerToolGrant {
            tool: "tool".to_string(),
            category,
            tool_schema_version: 1,
            unrestricted: false,
            schema_digest: Some(ee_mcp::trust::tool_schema_digest(&serde_json::json!({}))),
        }];
        let entries = tools
            .iter()
            .map(|tool| ee_mcp::trust::ManifestEntry {
                name: tool.tool.as_str(),
                schema_digest: tool.schema_digest.as_deref().unwrap_or_default(),
                category: tool.category.as_str(),
            })
            .collect::<Vec<_>>();
        let manifest = ee_mcp::trust::manifest_digest(&entries).unwrap();
        let identity = ee_mcp::trust::http_transport_identity("https://example.com/mcp", &[]);
        assert!(
            McpServerGrant::new_external(
                "mcp_server_external".to_string(),
                workspace,
                "remote".to_string(),
                identity,
                crate::policy::mcp_server_trust::granted_at_now(),
                tools,
                manifest,
            )
            .is_err(),
            "{category:?} must be rejected"
        );
    }

    let tool = McpServerToolGrant {
        tool: "run_command".to_string(),
        category: TrustCategory::Execute,
        tool_schema_version: 1,
        unrestricted: true,
        schema_digest: Some(ee_mcp::trust::tool_schema_digest(&serde_json::json!({}))),
    };
    assert!(tool.validate(McpGrantOrigin::External).is_err(), "unrestricted is builtin-only");

    let missing = McpServerToolGrant {
        tool: "query_graph".to_string(),
        category: TrustCategory::Read,
        tool_schema_version: 1,
        unrestricted: false,
        schema_digest: None,
    };
    assert!(
        missing.validate(McpGrantOrigin::External).is_err(),
        "external pins need schema digests"
    );
    assert!(missing.validate(McpGrantOrigin::Builtin).is_ok(), "builtin validation is unchanged");
}

#[test]
fn external_grants_reject_malformed_or_mismatched_manifest_digests() {
    let workspace = WorkspaceIdentity::from_canonical_root_bytes(b"/workspace");
    let identity = ee_mcp::trust::stdio_transport_identity(Path::new("/bin/srv"), &[], None, &[]);
    let mut tools = external_tools();
    let entries = tools
        .iter()
        .map(|tool| ee_mcp::trust::ManifestEntry {
            name: tool.tool.as_str(),
            schema_digest: tool.schema_digest.as_deref().unwrap_or_default(),
            category: tool.category.as_str(),
        })
        .collect::<Vec<_>>();
    let manifest = ee_mcp::trust::manifest_digest(&entries).unwrap();
    let base = |tools: Vec<McpServerToolGrant>, digest: String| {
        McpServerGrant::new_external(
            "mcp_server_external".to_string(),
            workspace,
            "atlas".to_string(),
            identity.clone(),
            crate::policy::mcp_server_trust::granted_at_now(),
            tools,
            digest,
        )
    };
    assert!(base(tools.clone(), "sha256:no".to_string()).is_err());
    let other = ee_mcp::trust::tool_schema_digest(&serde_json::json!({"type":"array"}));
    tools[0].schema_digest = Some(other);
    assert!(base(tools, manifest).is_err(), "pins must match the manifest digest");
}

#[test]
fn unrestricted_external_grant_round_trips_and_accepts_zero_pins() {
    let temp = tempfile::tempdir().unwrap();
    let root = workspace_root(temp.path(), "repo");
    let base = temp.path().join("state");
    let store = McpTrustStore::at(&base, &root).unwrap();
    let identity = ee_mcp::trust::stdio_transport_identity(
        Path::new("/usr/bin/atlas"),
        &["--serve".to_string()],
        Some(Path::new("/work")),
        &[],
    );
    let manifest = ee_mcp::trust::manifest_digest(&[]).unwrap();
    let grant = McpServerGrant::new_external_with_mode(
        String::from("mcp_server_external"),
        *store.workspace(),
        String::from("atlas"),
        identity,
        crate::policy::mcp_server_trust::granted_at_now(),
        Vec::new(),
        crate::policy::ExternalGrantOptions {
            manifest_digest: manifest,
            trust_mode: ee_mcp::trust::ExternalTrustMode::Unrestricted,
        },
    )
    .expect("unrestricted grant");
    store.add_grant(grant).unwrap();

    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("trust_mode = \"unrestricted\""), "{text}");
    let loaded = store.load().unwrap();
    assert_eq!(loaded.grants().len(), 1);
    assert_eq!(loaded.grants()[0].trust_mode, ee_mcp::trust::ExternalTrustMode::Unrestricted);
    assert!(loaded.grants()[0].tools.is_empty());

    // A bare pinned grant cannot carry zero pins.
    let error = McpServerGrant::new_external(
        String::from("mcp_server_pinned"),
        *store.workspace(),
        String::from("atlas"),
        loaded.grants()[0].transport_identity.clone(),
        crate::policy::mcp_server_trust::granted_at_now(),
        Vec::new(),
        ee_mcp::trust::manifest_digest(&[]).unwrap(),
    )
    .unwrap_err();
    assert!(error.contains("at least one pinned tool"), "{error}");
}
