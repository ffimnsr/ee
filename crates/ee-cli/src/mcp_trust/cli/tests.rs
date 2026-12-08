use super::*;

fn tools() -> Vec<DiscoveredTool> {
    ["query_graph", "save_note", "run_command"]
        .into_iter()
        .map(|name| DiscoveredTool {
            name: name.to_string(),
            description: None,
            schema_digest: ee_mcp::trust::tool_schema_digest(&serde_json::json!({
                "type": "object",
            })),
            annotations: discovery::ToolAnnotationsInfo::default(),
            suggested_category: "any",
        })
        .collect()
}

fn names(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

#[test]
fn external_tool_diff_reports_additions_removals_and_schema_changes() {
    let pinned: BTreeMap<&str, &str> =
        [("keep", "sha256:a"), ("gone", "sha256:b"), ("drift", "sha256:c")].into_iter().collect();
    let live: BTreeMap<&str, &str> =
        [("keep", "sha256:a"), ("drift", "sha256:d"), ("new", "sha256:e")].into_iter().collect();
    let (added, removed, changed) = external_tool_diff(&pinned, &live);
    assert_eq!(added, vec!["new"]);
    assert_eq!(removed, vec!["gone"]);
    assert_eq!(changed, vec!["drift"]);
}

#[test]
fn external_trust_report_lines_name_drift_and_retrust_command() {
    let report = ExternalTrustReport {
        server: "atlas".to_string(),
        transport: "stdio".to_string(),
        fingerprint: "external-stdio:sha256:aa".to_string(),
        trusted: true,
        transport_matches: false,
        mode: ee_mcp::trust::ExternalTrustMode::Pinned,
        pinned_manifest: Some("sha256:manifest".to_string()),
        pinned_tools: 2,
        added: vec!["new".to_string()],
        removed: vec!["gone".to_string()],
        changed: vec!["drift".to_string()],
        categories: String::from("read=1 write=0 delete=0 any=1"),
    };
    let lines = report.lines();
    assert!(lines[0].contains("mcp atlas:"), "{lines:?}");
    assert!(lines[0].contains("pins=2"), "{lines:?}");
    assert!(lines[0].contains("categories=read=1 write=0 delete=0 any=1"), "{lines:?}");
    assert!(lines[0].contains("manifest=sha256:manifest"), "{lines:?}");
    assert!(
        lines.iter().any(|line| line.contains("new tools") && line.contains("new")),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|line| line.contains("removed tools") && line.contains("gone")),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|line| line.contains("schema drift") && line.contains("drift")),
        "{lines:?}"
    );
    assert!(lines.iter().any(|line| line.contains("re-trust")), "{lines:?}");
}

#[test]
fn category_summary_counts_read_write_delete_any_and_execute() {
    let read = external_pin(
        &DiscoveredTool {
            name: String::from("read"),
            description: None,
            schema_digest: ee_mcp::trust::tool_schema_digest(&serde_json::json!({})),
            annotations: discovery::ToolAnnotationsInfo::default(),
            suggested_category: "read",
        },
        TrustCategory::Read,
    );
    let mut write = read.clone();
    write.category = TrustCategory::WriteCreate;
    let mut delete = read.clone();
    delete.category = TrustCategory::Delete;
    let mut any = read.clone();
    any.category = TrustCategory::Any;
    let mut execute = read.clone();
    execute.category = TrustCategory::Execute;
    let summary = category_summary(&[read, write, delete, any, execute]);
    assert_eq!(summary, "read=1 write=1 delete=1 any=1 execute=1");
    assert_eq!(category_summary(&[]), "read=0 write=0 delete=0 any=0");
}

#[test]
fn all_tools_pins_every_tool_as_any_and_read_overrides_exact_names() {
    let read = names(&["query_graph"]);
    let empty = Vec::new();
    let tiers = TierSelections {
        read: &read,
        create: &empty,
        write: &empty,
        delete: &empty,
        execute: &empty,
    };
    let pins = build_external_pins(&tools(), true, &tiers).unwrap();
    let by_name =
        pins.iter().map(|pin| (pin.tool.as_str(), pin.category)).collect::<BTreeMap<_, _>>();
    assert_eq!(by_name["query_graph"], TrustCategory::Read);
    assert_eq!(by_name["save_note"], TrustCategory::Any);
    assert_eq!(by_name["run_command"], TrustCategory::Any);
    assert!(pins.iter().all(|pin| pin.schema_digest.is_some()));
}

#[test]
fn tier_lists_pin_exact_categories_and_reject_duplicates() {
    let read = names(&["query_graph"]);
    let create = names(&["save_note"]);
    let write = names(&["save_note"]);
    let delete = Vec::new();
    let execute = names(&["run_command"]);
    let tiers = TierSelections {
        read: &read,
        create: &create,
        write: &write,
        delete: &delete,
        execute: &execute,
    };
    let error = build_external_pins(&tools(), false, &tiers).unwrap_err();
    assert!(error.contains("more than one category"), "{error}");

    let write = Vec::new();
    let duplicate = names(&["query_graph", "query_graph"]);
    let tiers = TierSelections {
        read: &duplicate,
        create: &empty(),
        write: &write,
        delete: &empty(),
        execute: &empty(),
    };
    assert!(build_external_pins(&tools(), false, &tiers).is_err());

    let tiers = TierSelections {
        read: &read,
        create: &create,
        write: &empty(),
        delete: &empty(),
        execute: &execute,
    };
    let pins = build_external_pins(&tools(), false, &tiers).unwrap();
    let by_name =
        pins.iter().map(|pin| (pin.tool.as_str(), pin.category)).collect::<BTreeMap<_, _>>();
    assert_eq!(by_name["query_graph"], TrustCategory::Read);
    assert_eq!(by_name["save_note"], TrustCategory::WriteCreate);
    assert_eq!(by_name["run_command"], TrustCategory::Execute);
}

#[test]
fn all_tools_pins_every_advertised_tool_with_tier_overrides() {
    let empty = empty();
    let write = names(&["save_note"]);
    let delete = names(&["run_command"]);
    let tiers = TierSelections {
        read: &empty,
        create: &empty,
        write: &write,
        delete: &delete,
        execute: &empty,
    };
    let pins =
        build_external_pins(&tools(), true, &tiers).expect("all-tools overrides are allowed");
    let by_name =
        pins.iter().map(|pin| (pin.tool.as_str(), pin.category)).collect::<BTreeMap<_, _>>();
    assert_eq!(pins.len(), 3, "all advertised tools stay pinned");
    assert_eq!(by_name["query_graph"], TrustCategory::Any);
    assert_eq!(by_name["save_note"], TrustCategory::WriteModify);
    assert_eq!(by_name["run_command"], TrustCategory::Delete);
}

#[test]
fn explicit_overrides_never_grant_execute_implicitly() {
    let empty = empty();
    let write = names(&["save_note"]);
    let tiers = TierSelections {
        read: &empty,
        create: &empty,
        write: &write,
        delete: &empty,
        execute: &empty,
    };
    let pins = build_external_pins(&tools(), true, &tiers).unwrap();
    assert!(pins.iter().all(|pin| pin.category != TrustCategory::Execute));
}

#[test]
fn unknown_tools_report_closest_advertised_names() {
    let empty = empty();
    let read = names(&["qurey_graph"]);
    let tiers = TierSelections {
        read: &read,
        create: &empty,
        write: &empty,
        delete: &empty,
        execute: &empty,
    };
    let error = build_external_pins(&tools(), false, &tiers).unwrap_err();
    assert!(error.contains("closest advertised tools: query_graph"), "{error}");
}

#[test]
fn display_annotations_never_drive_explicit_categories() {
    let mut tool = tools().into_iter().find(|tool| tool.name == "save_note").unwrap();
    tool.annotations.read_only_hint = Some(true);
    tool.annotations.destructive_hint = Some(false);
    let create = names(&["save_note"]);
    let empty = empty();
    let tiers = TierSelections {
        read: &empty,
        create: &create,
        write: &empty,
        delete: &empty,
        execute: &empty,
    };
    let pins = build_external_pins(std::slice::from_ref(&tool), false, &tiers).unwrap();
    assert_eq!(pins[0].category, TrustCategory::WriteCreate);
    let pins = build_external_pins(
        std::slice::from_ref(&tool),
        true,
        &TierSelections {
            read: &empty,
            create: &empty,
            write: &empty,
            delete: &empty,
            execute: &empty,
        },
    )
    .unwrap();
    assert_eq!(pins[0].category, TrustCategory::Any, "explicit tiers do not read display hints");
}

#[test]
fn bare_trust_auto_classifies_each_tool_from_its_suggestion() {
    let mut tools = tools();
    tools[0].suggested_category = "read";
    tools[1].suggested_category = "write_create";
    tools[2].suggested_category = "delete";
    let empty = empty();
    let pins = build_external_pins(
        &tools,
        false,
        &TierSelections {
            read: &empty,
            create: &empty,
            write: &empty,
            delete: &empty,
            execute: &empty,
        },
    )
    .unwrap();
    let by_name =
        pins.iter().map(|pin| (pin.tool.as_str(), pin.category)).collect::<BTreeMap<_, _>>();
    assert_eq!(by_name["query_graph"], TrustCategory::Read);
    assert_eq!(by_name["save_note"], TrustCategory::WriteCreate);
    assert_eq!(by_name["run_command"], TrustCategory::Delete);
}

#[test]
fn external_grants_reject_transport_flag() {
    let empty = empty();
    let options = GrantOptions {
        server: "atlas",
        transport: McpTrustTransport::Acp,
        all_tools: false,
        unrestricted: false,
        read: &empty,
        create: &empty,
        write: &empty,
        delete: &empty,
        execute_tool: &empty,
    };
    assert!(
        check_external_flags(&options, discovery::ExternalTransportKind::Stdio)
            .unwrap_err()
            .contains("ACP")
    );

    let options = GrantOptions { transport: McpTrustTransport::All, ..options };
    assert!(check_external_flags(&options, discovery::ExternalTransportKind::Stdio).is_ok());
    let stdio = GrantOptions { transport: McpTrustTransport::Stdio, ..options };
    assert!(check_external_flags(&stdio, discovery::ExternalTransportKind::Stdio).is_ok());
    let http = GrantOptions { transport: McpTrustTransport::StreamableHttp, ..options };
    assert!(check_external_flags(&http, discovery::ExternalTransportKind::StreamableHttp).is_ok());
    assert!(check_external_flags(&http, discovery::ExternalTransportKind::Stdio).is_err());
}

#[test]
fn builtin_grant_tools_match_the_application_manifest() {
    for transport in [ee_mcp::ToolTransport::Stdio, ee_mcp::ToolTransport::Acp] {
        let tools = builtin_grant_tools(transport);
        assert_eq!(tools, pinned_server_tools(transport));
        assert!(
            tools.iter().all(|tool| tool.category != TrustCategory::Execute),
            "terminal execution is granted only through `ee trust terminal`"
        );
    }
}

#[test]
fn status_detail_reports_external_transport_manifest_and_pins() {
    let read = names(&["query_graph"]);
    let create = names(&["save_note"]);
    let empty = empty();
    let pins = build_external_pins(
        &tools(),
        false,
        &TierSelections {
            read: &read,
            create: &create,
            write: &empty,
            delete: &empty,
            execute: &empty,
        },
    )
    .unwrap();
    let entries = pins
        .iter()
        .map(|pin| ee_mcp::trust::ManifestEntry {
            name: pin.tool.as_str(),
            schema_digest: pin.schema_digest.as_deref().unwrap_or_default(),
            category: pin.category.as_str(),
        })
        .collect::<Vec<_>>();
    let manifest = ee_mcp::trust::manifest_digest(&entries).unwrap();
    let grant = McpServerGrant::new_external(
        "mcp_server_atlas".to_string(),
        crate::policy::WorkspaceIdentity::from_canonical_root_bytes(b"/workspace"),
        "atlas".to_string(),
        "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .to_string(),
        "2026-11-26T00:00:00Z".to_string(),
        pins,
        manifest.clone(),
    )
    .unwrap();
    let lines = grant_detail_lines(&grant);
    assert!(lines.iter().any(|line| line == "    transport_kind: stdio"), "{lines:?}");
    assert!(lines.iter().any(|line| line == &format!("    manifest: {manifest}")), "{lines:?}");
    assert!(
        lines
            .iter()
            .any(|line| { line.contains("tool: query_graph category=read schema=sha256:") }),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| { line.contains("tool: save_note category=write_create schema=sha256:") }),
        "{lines:?}"
    );
}

#[test]
fn status_detail_keeps_builtin_tool_list_shape() {
    let grant = McpServerGrant::new(
        "mcp_server_builtin".to_string(),
        crate::policy::WorkspaceIdentity::from_canonical_root_bytes(b"/workspace"),
        "ee".to_string(),
        "stdio:ee --mcp-proxy".to_string(),
        "2026-11-26T00:00:00Z".to_string(),
        pinned_server_tools(ee_mcp::ToolTransport::Stdio),
    )
    .unwrap();
    let lines = grant_detail_lines(&grant);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].starts_with("    tools: "), "{lines:?}");
}

#[test]
fn untrusted_or_undecided_workspace_blocks_grants() {
    assert!(check_trusted_decision(Some(WorkspaceTrustDecision::Trusted)).is_ok());
    assert!(check_trusted_decision(Some(WorkspaceTrustDecision::Untrusted)).is_err());
    assert!(check_trusted_decision(None).is_err());
}

#[test]
fn grant_external_discovers_once_and_writes_override_pins() {
    use crate::tests::helpers::EnvVarGuard;
    use std::cell::Cell;

    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let _lock = crate::config::test_cwd_lock().lock().unwrap();
    let _home = EnvVarGuard::set("HOME", temp.path());
    let _state = EnvVarGuard::set("XDG_STATE_HOME", temp.path().join("state"));

    let discovered = DiscoveredServer {
        id: String::from("atlas"),
        transport: discovery::ExternalTransportKind::Stdio,
        transport_identity: String::from(
            "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ),
        tools: tools(),
    };
    let calls = Cell::new(0);
    let empty = empty();
    let write = names(&["save_note"]);
    let options = GrantOptions {
        server: "atlas",
        transport: McpTrustTransport::All,
        all_tools: true,
        unrestricted: false,
        read: &empty,
        create: &empty,
        write: &write,
        delete: &empty,
        execute_tool: &empty,
    };
    grant_external_with_discovery(&options, &workspace, |_, _| {
        calls.set(calls.get() + 1);
        Ok(discovered.clone())
    })
    .expect("grant succeeds");
    assert_eq!(calls.get(), 1, "grant must connect to the server exactly once");

    let store = McpTrustStore::default_for(&workspace).expect("store");
    let trust = store.load().expect("trust document");
    let grant = trust.grants().first().expect("grant written");
    assert_eq!(grant.tools.len(), 3, "all-tools keeps every advertised tool");
    let save_note = grant.tools.iter().find(|pin| pin.tool == "save_note").expect("pin");
    assert_eq!(save_note.category, TrustCategory::WriteModify);
    assert_eq!(category_summary(&grant.tools), "read=0 write=1 delete=0 any=2");
}

#[test]
fn unrestricted_status_lines_never_contradict_the_mode() {
    let identity = String::from(
        "external-stdio:sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    );
    let grant = McpServerGrant::new_external_with_mode(
        String::from("mcp_server_atlas"),
        crate::policy::WorkspaceIdentity::from_canonical_root_bytes(b"/workspace"),
        String::from("atlas"),
        identity.clone(),
        String::from("2026-11-26T00:00:00Z"),
        Vec::new(),
        ee_mcp::trust::manifest_digest(&[]).unwrap(),
        ExternalTrustMode::Unrestricted,
    )
    .unwrap();
    let discovered = DiscoveredServer {
        id: String::from("atlas"),
        transport: discovery::ExternalTransportKind::Stdio,
        transport_identity: identity,
        tools: tools(),
    };
    let report = build_external_report(&discovered, Some(&grant));
    let lines = report.lines();
    assert!(lines[0].contains("mode=unrestricted"), "{lines:?}");
    assert!(lines[0].contains("pins=0"), "{lines:?}");
    assert!(!lines[0].contains("unrestricted=false"), "{lines:?}");
    assert!(!lines[0].contains("terminal-unrestricted=true"), "{lines:?}");
}

fn empty() -> Vec<String> {
    Vec::new()
}
