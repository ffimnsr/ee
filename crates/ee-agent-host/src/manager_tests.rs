use super::*;
use crate::inbound::DenyAllHandler;
use crate::process::AgentProcessConfig;
use ee_agent_orchestrator::{
    ContextPackConfig, POTENTIALLY_STALE_WORKSPACE_MEMORY_WARNING, WorkspaceRecallFreshnessPolicy,
};
use ee_mcp::WorkspaceFactProvenance;

fn recalled_fact(key: &str) -> WorkspaceFact {
    WorkspaceFact {
        id: 1,
        namespace: "default".to_string(),
        key: key.to_string(),
        value: "tree-sitter stays backend-owned".to_string(),
        kind: "architecture".to_string(),
        authority: "host_verified".to_string(),
        freshness: "current".to_string(),
        state: "active".to_string(),
        provenance: WorkspaceFactProvenance {
            source_kind: "validation".to_string(),
            source_id: format!("source:{key}"),
            revision: None,
            fingerprint: None,
            verified_at: None,
        },
        selection_reason: Some("exact_key".to_string()),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        updated_at: "2026-01-01T00:00:00Z".to_string(),
        expires_at: None,
        content_hash: "hash".to_string(),
        schema_version: 1,
    }
}

fn manager() -> AgentManager {
    let mut config = AgentManagerConfig::default();
    config.agents.insert("primary".into(), AgentProcessConfig::new("echo"));
    config.agents.insert("secondary".into(), AgentProcessConfig::new("cat"));
    let (events, _rx) = mpsc::unbounded_channel();
    AgentManager::new(config, Arc::new(DenyAllHandler), events)
}

#[test]
fn per_agent_protocol_override_defaults_to_the_caller_version() {
    let mut config = AgentManagerConfig::default();
    config.agents.insert("primary".into(), AgentProcessConfig::new("echo"));
    config.agents.insert("secondary".into(), AgentProcessConfig::new("cat"));
    config.protocols.insert("primary".into(), ProtocolPreference::V2);
    let (events, _rx) = mpsc::unbounded_channel();
    let manager = AgentManager::new(config, Arc::new(DenyAllHandler), events);

    assert_eq!(
        manager.protocol_preference_for("primary", ProtocolPreference::Auto),
        ProtocolPreference::V2
    );
    assert_eq!(
        manager.protocol_preference_for("secondary", ProtocolPreference::Auto),
        ProtocolPreference::Auto
    );
    assert_eq!(
        manager.protocol_preference_for("unknown", ProtocolPreference::V1),
        ProtocolPreference::V1
    );
}

#[test]
fn plugin_status_is_forwarded_to_the_frontend() {
    let mut config = AgentManagerConfig::default();
    config.agents.insert("primary".into(), AgentProcessConfig::new("echo"));
    let (events, mut rx) = mpsc::unbounded_channel();
    let manager = AgentManager::new(config, Arc::new(DenyAllHandler), events);
    manager.publish_plugin_status(
        "primary",
        ee_agent_orchestrator::plugin_runtime::AgentHealthReport {
            generation: 3,
            plugins: Vec::new(),
            diagnostics: 0,
        },
    );
    match rx.try_recv().expect("event forwarded") {
        AgentEvent::PluginStatusChanged { agent_id, report } => {
            assert_eq!(agent_id, "primary");
            assert_eq!(report.generation, 3);
        }
        other => panic!("unexpected event: {other:?}"),
    }
}

#[test]
fn bounded_recall_calls_every_query_and_projects_deduplicated_facts() {
    let context = WorkspaceRecallContext {
        current_request: "parser ownership".to_string(),
        active_files: vec!["src/parser.rs".to_string()],
        resolved_symbols: vec!["parse_file".to_string()],
        focus_keys: vec!["architecture:parser".to_string()],
        ..WorkspaceRecallContext::default()
    };
    let mut called = Vec::new();

    let pack = build_context_pack_with_workspace_recaller(
        ContextPackBuilder::new(ContextPackConfig::default()),
        &context,
        |query, limit| {
            called.push((query.to_string(), limit));
            Ok::<_, ()>(WorkspaceFactsResult {
                facts: vec![recalled_fact("architecture:parser")],
                total: 1,
                omitted: 0,
                truncated: false,
            })
        },
    );

    assert_eq!(
        called.iter().map(|(query, _)| query.as_str()).collect::<Vec<_>>(),
        vec![
            "parser ownership",
            "parser",
            "ownership",
            "src/parser.rs",
            "parse_file",
            "architecture:parser",
        ]
    );
    assert!(
        called.iter().all(|(_, limit)| {
            *limit == ee_agent_orchestrator::DEFAULT_MAX_WORKSPACE_MEMORY_FACTS
        })
    );
    assert_eq!(pack.workspace_memory.len(), 1);
    assert_eq!(pack.workspace_memory[0].key, "architecture:parser");
}

#[test]
fn bounded_recall_failure_or_malformed_fact_fails_closed() {
    let context = WorkspaceRecallContext {
        current_request: "parser".to_string(),
        ..WorkspaceRecallContext::default()
    };
    let failed = build_context_pack_with_workspace_recaller(
        ContextPackBuilder::new(ContextPackConfig::default()),
        &context,
        |_, _| Err::<WorkspaceFactsResult, _>("unavailable"),
    );
    let malformed = build_context_pack_with_workspace_recaller(
        ContextPackBuilder::new(ContextPackConfig::default()),
        &context,
        |_, _| {
            let mut fact = recalled_fact("architecture:parser");
            fact.authority = "unknown".to_string();
            Ok::<_, ()>(WorkspaceFactsResult {
                facts: vec![fact],
                total: 1,
                omitted: 0,
                truncated: false,
            })
        },
    );

    assert!(failed.workspace_memory.is_empty());
    assert!(malformed.workspace_memory.is_empty());
}

#[test]
fn bounded_recall_includes_stale_only_under_explicit_policy() {
    let context = WorkspaceRecallContext {
        current_request: "parser".to_string(),
        freshness_policy: WorkspaceRecallFreshnessPolicy::IncludePotentiallyStaleWithWarning,
        ..WorkspaceRecallContext::default()
    };
    let pack = build_context_pack_with_workspace_recaller(
        ContextPackBuilder::new(ContextPackConfig::default()),
        &context,
        |_, _| {
            let mut fact = recalled_fact("architecture:parser");
            fact.freshness = "revision_bound".to_string();
            fact.state = "stale".to_string();
            Ok::<_, ()>(WorkspaceFactsResult {
                facts: vec![fact],
                total: 1,
                omitted: 0,
                truncated: false,
            })
        },
    );

    assert_eq!(pack.workspace_memory.len(), 1);
    assert_eq!(
        pack.workspace_memory_warnings,
        vec![POTENTIALLY_STALE_WORKSPACE_MEMORY_WARNING.to_string()]
    );
}

#[tokio::test]
async fn manager_starts_with_no_connections() {
    let manager = manager();
    assert_eq!(manager.live_connection_count(), 0);
    assert_eq!(manager.agent_ids(), vec!["primary".to_string(), "secondary".to_string()]);
}

#[tokio::test]
async fn resolve_default_agent_uses_explicit_or_singleton() {
    let manager = manager();
    assert_eq!(manager.resolve_default_agent(Some("secondary")), Some("secondary".into()));
    assert_eq!(manager.resolve_default_agent(Some("missing")), None);
    assert_eq!(manager.resolve_default_agent(None), None); // ambiguous

    let mut single = AgentManagerConfig::default();
    single.agents.insert("only".into(), AgentProcessConfig::new("echo"));
    let (events, _rx) = mpsc::unbounded_channel();
    let single_manager = AgentManager::new(single, Arc::new(DenyAllHandler), events);
    assert_eq!(single_manager.resolve_default_agent(None), Some("only".into()));
}

#[tokio::test]
async fn unknown_agent_fails_typed() {
    let manager = manager();
    let error = manager
        .new_session("nope", vec![PathBuf::from("/tmp")], Vec::new(), None)
        .await
        .unwrap_err();
    assert!(matches!(error, AgentError::UnknownAgent(_)));
}

#[tokio::test]
async fn reconfigure_swaps_launch_config_without_restarting_the_manager() {
    let manager = manager();
    let mut config = AgentManagerConfig::default();
    config.agents.insert("primary".into(), AgentProcessConfig::new("changed"));
    manager.reconfigure(config).await;
    assert_eq!(manager.agent_ids(), vec!["primary".to_string()]);
    assert_eq!(manager.agent_config("primary").expect("configured").command, "changed");
    assert!(!manager.has_agent("secondary"));
}
