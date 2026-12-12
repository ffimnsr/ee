use super::*;

fn app_with_workspace_memory(temp: &tempfile::TempDir, enabled: bool) -> App {
    std::fs::write(
        temp.path().join(".ee.toml"),
        format!(
            "# preserve me\n[agents]\nenabled = true\n\n[agents.workspace_memory]\nenabled = {enabled}\ncandidate_retention_days = 11\n"
        ),
    )
    .unwrap();
    let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
    let original = std::env::current_dir().unwrap();
    std::env::set_current_dir(temp.path()).unwrap();
    let app = App::from_path(None).unwrap();
    std::env::set_current_dir(original).unwrap();
    drop(_cwd_lock);
    app
}

#[test]
fn unit_tests_never_resolve_secrets_from_the_real_store() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = app_with_workspace_memory(&temp, false);
    assert!(
        app.agents.secret_store().is_none(),
        "unit tests must not fall back to the developer's OS keychain"
    );
}

#[test]
fn memory_store_commands_delete_notes_curated_and_experience() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = app_with_workspace_memory(&temp, true);
    app.project_knowledge =
        crate::app::agent_knowledge::ProjectKnowledge::new(Some(temp.path().join("notes.json")));
    app.project_knowledge.save_note("scope", "note", "note body").unwrap();
    app.agents_memory_notes_command("delete scope note");
    assert!(app.project_knowledge.read_note("scope", "note").is_err());

    let curated = temp.path().join(".agents/memories/curated.md");
    std::fs::create_dir_all(curated.parent().unwrap()).unwrap();
    std::fs::write(
        &curated,
        "---\nname: curated\ndescription: Curated\nimportance: normal\n---\n\nBody.\n",
    )
    .unwrap();
    app.agents_memory_curated_command("delete curated");
    assert!(!curated.exists(), "curated delete removes the workspace entry");

    let entry = ee_agent_orchestrator::user_experience::ExperienceEntry {
        seq: 1,
        domain: String::from("rust"),
        task: String::from("store cleanup"),
        confidence: ee_agent_orchestrator::user_experience::ExperienceConfidence::Medium,
        edits: vec![ee_agent_orchestrator::user_experience::EditRow {
            component: String::from("tool_guidance.md"),
            candidates: Vec::new(),
            change: String::from("change"),
            observed: String::from("observed"),
            verdict: ee_agent_orchestrator::user_experience::EditVerdict::Helped,
        }],
        cue: None,
        lesson: Some(String::from("lesson")),
        evidence: None,
        content: String::new(),
        scope: ee_agent_orchestrator::user_experience::ExperienceScope::Workspace,
        path: PathBuf::new(),
        display_path: String::new(),
    };
    let entry_dir = ee_agent_orchestrator::user_experience::save_entry_at(
        &temp.path().join(".agents/experience"),
        &entry,
        None,
    )
    .expect("experience entry");
    app.agents_memory_experience_command("delete rust 1");
    assert!(!entry_dir.exists(), "experience delete removes the entry directory");
}

#[test]
fn workspace_memory_enable_and_plain_disable_persist_without_deletion() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = app_with_workspace_memory(&temp, false);

    app.agents_memory_command("enable");
    assert!(app.config.agents.workspace_memory.enabled);
    let enabled = std::fs::read_to_string(temp.path().join(".ee.toml")).unwrap();
    assert!(enabled.contains("# preserve me"));
    assert!(enabled.contains("enabled = true\ncandidate_retention_days = 11"));

    app.agents_memory_command("disable");
    assert!(!app.config.agents.workspace_memory.enabled);
    let disabled = std::fs::read_to_string(temp.path().join(".ee.toml")).unwrap();
    assert!(disabled.contains("enabled = false\ncandidate_retention_days = 11"));
    assert!(app.agents.approvals.is_empty());
    assert!(app.backend.status_message.as_deref().is_some_and(|message| message.contains("kept")));
}

#[test]
fn workspace_memory_switch_applies_live_to_running_host() {
    let _cwd_lock = crate::config::test_cwd_lock().lock().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let _state_guard =
        crate::config::TestEnvVarGuard::set("XDG_STATE_HOME", temp.path().join("state-home"));
    let mut app = app_with_workspace_memory(&temp, true);
    app.ensure_agents_host();
    assert!(
        app.agents.host.as_ref().unwrap().manager.workspace_memory_status().enabled,
        "enabled config starts an active memory host"
    );

    app.agents_memory_command("disable");
    assert!(
        !app.agents.host.as_ref().unwrap().manager.workspace_memory_status().enabled,
        "disable reaches the live host without restart"
    );
    assert!(
        app.backend
            .status_message
            .as_deref()
            .is_some_and(|message| message.contains("Applied live")),
        "status must not claim a restart is required"
    );

    app.agents_memory_command("enable");
    assert!(
        app.agents.host.as_ref().unwrap().manager.workspace_memory_status().enabled,
        "enable reaches the live host without restart"
    );
}

#[test]
fn workspace_memory_disable_delete_queues_one_time_confirmation_before_config_change() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = app_with_workspace_memory(&temp, true);

    app.queue_workspace_memory_disable_delete(temp.path().join(".ee.toml"));

    assert_eq!(app.agents.approvals.len(), 1);
    let prompt = app.agents.approvals.front().unwrap();
    assert!(prompt.detail.contains("operation: disable --delete"));
    assert_eq!(
        prompt.options,
        vec![
            (String::from("Allow once"), super::super::agent_bridge::ApprovalChoice::AllowOnce),
            (String::from("Deny"), super::super::agent_bridge::ApprovalChoice::DenyOnce),
        ]
    );
    let contents = std::fs::read_to_string(temp.path().join(".ee.toml")).unwrap();
    assert!(contents.contains("enabled = true\ncandidate_retention_days = 11"));
}

#[test]
fn workspace_memory_slash_registry_and_rendering_include_metadata() {
    assert!(LOCAL_AGENT_SLASH_COMMANDS.contains(&"memory"));
    assert!(
        LOCAL_AGENT_SLASH_HELP
            .iter()
            .any(|(command, _)| { command.starts_with("/memory enable|disable") })
    );
    let fact = ee_mcp::WorkspaceFact {
        id: 1,
        namespace: String::from("default"),
        key: String::from("build.command"),
        value: String::from("cargo test --quiet"),
        kind: String::from("command"),
        authority: String::from("user_asserted"),
        freshness: String::from("current"),
        state: String::from("active"),
        provenance: ee_mcp::WorkspaceFactProvenance {
            source_kind: String::from("user"),
            source_id: String::from("approval"),
            revision: None,
            fingerprint: None,
            verified_at: Some(String::from("2026-09-01T00:00:00Z")),
        },
        selection_reason: Some(String::from("exact_key")),
        created_at: String::from("2026-09-01T00:00:00Z"),
        updated_at: String::from("2026-09-01T00:00:00Z"),
        expires_at: None,
        content_hash: String::from("hash"),
        schema_version: 1,
    };
    let rendered = App::render_workspace_fact(&fact);
    for metadata in [
        "authority: user_asserted",
        "freshness: current",
        "state: active",
        "source: user:approval",
        "verified: 2026-09-01T00:00:00Z",
        "selection: exact_key",
    ] {
        assert!(rendered.contains(metadata), "missing {metadata}: {rendered}");
    }
}
