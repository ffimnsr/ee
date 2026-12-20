use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::super::*;
use super::common::*;
// The process cwd is process-global; lock it while mutating.
#[test]
fn agents_settings_enabled_by_default() {
    let settings = EditorSettings::default();

    assert!(settings.agents.enabled, "agents mode defaults on; servers decide whether it can run");
    assert!(settings.agents.default_agent.is_none());
    assert_eq!(settings.agents.max_concurrent_prompts, 4);
    assert_eq!(
        settings.agents.read_only_modes,
        BTreeSet::from([String::from("ask"), String::from("plan")]),
        "ask and plan never receive trusted-write auto-approval"
    );
    assert!(settings.agents.servers.is_empty());
    assert!(settings.mcp.servers.is_empty());
    assert_eq!(settings.agents.sandbox.terminal.mode, TerminalSandboxMode::Granted);
    assert_eq!(settings.agents.sandbox.terminal.read, ee_sandbox::ReadAccess::Broad);
    assert_eq!(settings.agents.sandbox.terminal.network, ee_sandbox::NetworkAccess::Allow);
    assert_eq!(settings.agents.sandbox.terminal.on_unavailable, SandboxUnavailable::Prompt);
    assert!(!settings.agents.sandbox.terminal.limits.is_enabled());
    assert_eq!(settings.agents.sandbox.agent_process.mode, AgentProcessSandboxMode::Off);
    assert_eq!(settings.agents.sandbox.agent_process.read, ee_sandbox::ReadAccess::Broad);
    assert_eq!(settings.agents.sandbox.agent_process.network, ee_sandbox::NetworkAccess::Allow);
    assert_eq!(settings.agents.sandbox.agent_process.on_unavailable, SandboxUnavailable::Deny);
}

#[test]
fn sandbox_config_shares_defaults_and_is_host_global_only() {
    let raw: EeToml = toml::from_str(
        r#"
[agents.sandbox]
read = "workspace"
network = "allow"
on_unavailable = "deny"
write_paths = ["/tmp/cache"]

[agents.sandbox.limits]
wall_seconds = 5
max_rss_bytes = 1024

[agents.sandbox.terminal]
mode = "all"

[agents.sandbox.agent_process]
mode = "workspace-write"
network = "deny"
"#,
    )
    .unwrap();
    let mut settings = EditorSettings::default();
    settings.merge_toml(&raw, ConfigLayerKind::UserXdg);
    assert_eq!(settings.agents.sandbox.terminal.mode, TerminalSandboxMode::All);
    assert_eq!(settings.agents.sandbox.agent_process.mode, AgentProcessSandboxMode::WorkspaceWrite);
    for scope in [
        (
            &settings.agents.sandbox.terminal.read,
            &settings.agents.sandbox.terminal.on_unavailable,
            &settings.agents.sandbox.terminal.write_paths,
            &settings.agents.sandbox.terminal.limits,
        ),
        (
            &settings.agents.sandbox.agent_process.read,
            &settings.agents.sandbox.agent_process.on_unavailable,
            &settings.agents.sandbox.agent_process.write_paths,
            &settings.agents.sandbox.agent_process.limits,
        ),
    ] {
        assert_eq!(*scope.0, ee_sandbox::ReadAccess::Workspace);
        assert_eq!(*scope.1, SandboxUnavailable::Deny);
        assert_eq!(*scope.2, vec![Path::new("/tmp/cache").to_path_buf()]);
        assert_eq!(scope.3.wall_seconds, Some(5));
        assert_eq!(scope.3.max_rss_bytes, Some(1024));
    }
    assert_eq!(settings.agents.sandbox.terminal.network, ee_sandbox::NetworkAccess::Allow);
    assert_eq!(
        settings.agents.sandbox.agent_process.network,
        ee_sandbox::NetworkAccess::Deny,
        "scope overrides win over shared defaults"
    );

    let raw: EeToml = toml::from_str("[agents.sandbox.terminal]\nmode = \"off\"\n").unwrap();
    settings.merge_toml(&raw, ConfigLayerKind::Ancestor);
    assert_eq!(
        settings.agents.sandbox.terminal.mode,
        TerminalSandboxMode::All,
        "repository config cannot disable the sandbox"
    );

    let legacy = toml::from_str::<EeToml>("[agents.terminal_sandbox]\nmode = \"off\"\n");
    assert!(legacy.is_err(), "the legacy asymmetric table is removed, not aliased");
}
#[test]
fn ee_toml_parses_agents_settings() {
    let toml = r#"
[agents]
enabled = true
default_agent = "helper"
max_concurrent_prompts = 2

[agents.servers.helper]
label = "Local Helper"
command = "ee-helper"
args = ["serve"]
env = { EE_AGENT_MODE = "1" }
cwd = "/tmp/agent"

[agents.servers.other]
command = "other-agent"
"#;
    let raw: EeToml = toml::from_str(toml).unwrap();
    assert_eq!(raw.agents.as_ref().unwrap().enabled, Some(true));

    let mut settings = EditorSettings::default();
    settings.merge_toml(&raw, ConfigLayerKind::UserXdg);

    assert!(settings.agents.enabled);
    assert_eq!(settings.agents.default_agent.as_deref(), Some("helper"));
    assert_eq!(settings.agents.max_concurrent_prompts, 2);
    let helper = settings.agents.servers.get("helper").unwrap();
    assert_eq!(helper.label.as_deref(), Some("Local Helper"));
    assert_eq!(helper.command, "ee-helper");
    assert_eq!(helper.args, vec!["serve"]);
    assert_eq!(helper.env.get("EE_AGENT_MODE").map(|v| v.raw.as_str()), Some("1"));
    assert_eq!(helper.cwd.as_deref(), Some(Path::new("/tmp/agent")));
    assert_eq!(settings.agents.servers.len(), 2);
}
#[test]
fn agents_read_only_modes_parse_and_repository_layers_cannot_remove_them() {
    let raw: EeToml =
        toml::from_str("[agents]\nread_only_modes = [\"ask\", \"review\"]\n").unwrap();
    let mut settings = EditorSettings::default();
    settings.merge_toml(&raw, ConfigLayerKind::UserXdg);
    assert_eq!(
        settings.agents.read_only_modes,
        BTreeSet::from([String::from("ask"), String::from("review")]),
        "host-global config owns the full read-only set"
    );

    // Repository config may add read-only modes but must never remove one.
    let raw: EeToml = toml::from_str("[agents]\nread_only_modes = [\"plan\"]\n").unwrap();
    settings.merge_toml(&raw, ConfigLayerKind::Ancestor);
    assert_eq!(
        settings.agents.read_only_modes,
        BTreeSet::from([String::from("ask"), String::from("plan"), String::from("review")]),
        "repository layers only add read-only modes"
    );
}
#[test]
fn agents_approval_alignment_parses_and_fails_closed_on_unknown_values() {
    assert_eq!(
        EditorSettings::default().agents.approval.alignment,
        AgentAlignmentMode::Exact,
        "default alignment is exact"
    );

    let raw: EeToml = toml::from_str(
        "[agents]\nenabled = true\n\n[agents.approval]\nalignment = \"heuristic\"\n",
    )
    .unwrap();
    let mut settings = EditorSettings::default();
    settings.merge_toml(&raw, ConfigLayerKind::UserXdg);
    assert_eq!(settings.agents.approval.alignment, AgentAlignmentMode::Heuristic);

    // Unknown values keep the previous mode instead of widening authority.
    let raw: EeToml = toml::from_str("[agents.approval]\nalignment = \"yolo\"\n").unwrap();
    settings.merge_toml(&raw, ConfigLayerKind::UserXdg);
    assert_eq!(settings.agents.approval.alignment, AgentAlignmentMode::Heuristic);
}
#[test]
fn agents_permissions_parse_into_the_merged_layer() {
    let raw: EeToml = toml::from_str(
        r#"
[agents]

[agents.permissions]
edit = "ask"
bash = { "cargo *" = "allow", "rm *" = "deny" }
"#,
    )
    .unwrap();
    let mut settings = EditorSettings::default();
    settings.merge_toml(&raw, ConfigLayerKind::UserXdg);

    let permissions = settings.agents.permissions.expect("permissions parsed");
    let table = permissions.as_object().expect("permissions is a table");
    assert_eq!(table.get("edit"), Some(&serde_json::json!("ask")));
    assert_eq!(
        table.get("bash").and_then(|bash| bash.get("cargo *")),
        Some(&serde_json::json!("allow"))
    );
}

#[test]
fn repository_permissions_cannot_grant_allow() {
    let host: EeToml = toml::from_str("[agents.permissions]\nbash = \"allow\"\n").unwrap();
    let mut settings = EditorSettings::default();
    settings.merge_toml(&host, ConfigLayerKind::UserXdg);
    assert_eq!(settings.agents.permissions, Some(serde_json::json!({ "bash": "allow" })));

    // A checked-in repository layer cannot widen authority with allow/ask.
    let repo: EeToml = toml::from_str("[agents.permissions]\nbash = \"ask\"\n").unwrap();
    settings.merge_toml(&repo, ConfigLayerKind::Ancestor);
    assert_eq!(
        settings.agents.permissions,
        Some(serde_json::json!({ "bash": "allow" })),
        "repository allow/ask rules are ignored"
    );

    // Deny-only repository rules merge on top of the host-global ruleset
    // instead of wiping it; deny wins at evaluation time.
    let deny: EeToml = toml::from_str("[agents.permissions]\nbash = \"deny\"\n").unwrap();
    settings.merge_toml(&deny, ConfigLayerKind::Ancestor);
    assert_eq!(
        settings.agents.permissions,
        Some(serde_json::json!([
            { "action": "bash", "resource": "*", "effect": "allow" },
            { "action": "bash", "resource": "*", "effect": "deny" }
        ])),
        "repository deny rules are appended to host-global rules"
    );
}

#[test]
fn typed_approval_classifier_is_host_global_and_repository_can_only_disable() {
    let raw: EeToml = toml::from_str(
        "[agents.approval]\nclassifier = \"auto\"\nclassifier_model = \"rubber_duck\"\n",
    )
    .unwrap();
    let mut settings = EditorSettings::default();
    settings.merge_toml(&raw, ConfigLayerKind::UserXdg);
    assert_eq!(settings.agents.approval.classifier, Some(crate::config::ClassifierMode::Auto));
    assert_eq!(settings.agents.approval.classifier_model.as_deref(), Some("rubber_duck"));

    let repo: EeToml = toml::from_str("[agents.approval]\nclassifier = \"auto\"\n").unwrap();
    settings.merge_toml(&repo, ConfigLayerKind::Ancestor);
    assert_eq!(
        settings.agents.approval.classifier,
        Some(crate::config::ClassifierMode::Auto),
        "a repository layer cannot enable or re-enable the classifier"
    );

    let disable: EeToml = toml::from_str("[agents.approval]\nclassifier = \"off\"\n").unwrap();
    settings.merge_toml(&disable, ConfigLayerKind::Ancestor);
    assert_eq!(settings.agents.approval.classifier, Some(crate::config::ClassifierMode::Off));
}

#[test]
fn repository_config_cannot_enable_heuristic_alignment() {
    // Host-global config may broaden approval reuse; repository (ancestor)
    // config may only restrict it.
    let raw: EeToml = toml::from_str(
        "[agents]\nenabled = true\n\n[agents.approval]\nalignment = \"heuristic\"\n",
    )
    .unwrap();
    let mut settings = EditorSettings::default();
    settings.merge_toml(&raw, ConfigLayerKind::Ancestor);
    assert_eq!(settings.agents.approval.alignment, AgentAlignmentMode::Exact);

    // A repository layer may still disable or pin exact alignment.
    let raw: EeToml = toml::from_str("[agents.approval]\nalignment = \"off\"\n").unwrap();
    settings.merge_toml(&raw, ConfigLayerKind::Ancestor);
    assert_eq!(settings.agents.approval.alignment, AgentAlignmentMode::Off);
}
#[test]
fn agent_env_secret_reference_from_xdg_layer_is_preserved() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    write_config_layer(&env, ConfigLayerKind::UserXdg, AGENT_REF_TOML);

    let settings = load_for(&env);
    let server = settings.agents.servers.get("gh").expect("server merged");
    let key = server.env.get("OPENROUTER_API_KEY").expect("env value");
    assert_eq!(key.raw, "secret://openrouter-api-key", "raw reference preserved");
    assert_eq!(key.layer, ConfigLayerKind::UserXdg);
    let literal = server.env.get("LANG").expect("literal");
    assert_eq!(literal.raw, "en_US.UTF-8");
    assert_eq!(literal.layer, ConfigLayerKind::UserXdg);
}
#[test]
fn agent_env_secret_reference_from_legacy_user_layer_is_preserved() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    write_config_layer(&env, ConfigLayerKind::UserLegacy, AGENT_REF_TOML);

    let settings = load_for(&env);
    let key = settings
        .agents
        .servers
        .get("gh")
        .expect("server merged")
        .env
        .get("OPENROUTER_API_KEY")
        .expect("env value");
    assert_eq!(key.raw, "secret://openrouter-api-key");
    assert_eq!(key.layer, ConfigLayerKind::UserLegacy);
}
#[test]
fn agent_env_secret_reference_from_system_layer_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    write_config_layer(&env, ConfigLayerKind::System, AGENT_REF_TOML);

    let settings = load_for(&env);
    assert!(
        !settings.agents.servers.contains_key("gh"),
        "system-layer secret reference must not merge"
    );
}
#[test]
fn agent_env_secret_reference_from_ancestor_layer_is_preserved() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    write_config_layer(&env, ConfigLayerKind::Ancestor, AGENT_REF_TOML);

    let settings = load_for(&env);
    let server = settings.agents.servers.get("gh").expect("server merged");
    let key = server.env.get("OPENROUTER_API_KEY").expect("env value");
    assert_eq!(key.raw, "secret://openrouter-api-key", "workspace reference merges");
    assert_eq!(
        key.layer,
        ConfigLayerKind::Ancestor,
        "provenance drives the workspace trust gate at resolve time"
    );
}
#[test]
fn agent_env_project_literal_override_wins_over_global_literal() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    write_config_layer(
        &env,
        ConfigLayerKind::UserXdg,
        r#"
[agents.servers.gh]
command = "agent-bin"
env = { OPENROUTER_API_KEY = "global-literal" }
"#,
    );
    write_config_layer(
        &env,
        ConfigLayerKind::Ancestor,
        r#"
[agents.servers.gh]
command = "agent-bin"
env = { OPENROUTER_API_KEY = "project-literal" }
"#,
    );

    let settings = load_for(&env);
    let key = settings
        .agents
        .servers
        .get("gh")
        .expect("server merged")
        .env
        .get("OPENROUTER_API_KEY")
        .expect("env value");
    assert_eq!(key.raw, "project-literal", "higher-priority literal replaces global");
    assert_eq!(key.layer, ConfigLayerKind::Ancestor);
}
#[test]
fn ancestor_reference_overlays_lower_layer_literal() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    write_config_layer(
        &env,
        ConfigLayerKind::UserXdg,
        r#"
[agents.servers.gh]
command = "agent-bin"
env = { OPENROUTER_API_KEY = "global-literal" }
"#,
    );
    // The higher-priority workspace layer replaces the literal with a
    // reference; resolution still requires the workspace trust decision.
    write_config_layer(&env, ConfigLayerKind::Ancestor, AGENT_REF_TOML);

    let settings = load_for(&env);
    let key = settings
        .agents
        .servers
        .get("gh")
        .expect("server merged")
        .env
        .get("OPENROUTER_API_KEY")
        .expect("env value");
    assert_eq!(key.raw, "secret://openrouter-api-key");
    assert_eq!(key.layer, ConfigLayerKind::Ancestor);
}
#[test]
fn env_only_global_server_drops_silently_without_command() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    write_config_layer(
        &env,
        ConfigLayerKind::UserXdg,
        r#"
[agents]
enabled = true

[agents.servers.assistant.env]
OPENROUTER_API_KEY = "secret://openrouter-api-key"
"#,
    );

    let settings = load_for(&env);

    assert!(settings.agents.servers.is_empty(), "env-only entry is inert and dropped");
}
#[test]
fn env_only_global_server_completes_from_workspace_command() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    write_config_layer(
        &env,
        ConfigLayerKind::UserXdg,
        r#"
[agents.servers.gh]
env = { OPENROUTER_API_KEY = "global-literal" }
"#,
    );
    write_config_layer(
        &env,
        ConfigLayerKind::Ancestor,
        r#"
[agents]
enabled = true

[agents.servers.gh]
command = "agent-bin"
"#,
    );

    let settings = load_for(&env);
    let key = settings
        .agents
        .servers
        .get("gh")
        .expect("server completed by workspace command")
        .env
        .get("OPENROUTER_API_KEY")
        .expect("global env merged into completed server");
    assert_eq!(key.raw, "global-literal");
}
#[test]
fn validate_agent_server_rejects_malformed_secret_reference_with_field_path() {
    let server = AgentServerToml {
        label: None,
        command: Some(String::from("agent-bin")),
        args: None,
        env: BTreeMap::from([(
            String::from("OPENROUTER_API_KEY"),
            String::from("secret://bad name"),
        )]),
        cwd: None,
        protocol: None,
        mcp_servers: None,
        ..Default::default()
    };
    let err = validate_agent_server("gh", &server).expect_err("rejected");
    assert!(err.contains("agents.servers.gh.env.OPENROUTER_API_KEY"), "field path: {err}");
    assert!(!err.contains("bad name"), "no raw value echo: {err}");
}
#[test]
fn agent_env_embedded_secret_reference_is_rejected_in_every_layer() {
    // Env values are exact-reference-only: a value that merely embeds the
    // prefix is a mistaken template, not a literal, so it fails validation
    // instead of reaching the agent process unexpanded.
    for raw in ["https://api.example.com/secret://openrouter-api-key", "see secret://docs"] {
        let server = AgentServerToml {
            label: None,
            command: Some(String::from("agent-bin")),
            args: None,
            env: BTreeMap::from([(String::from("ENDPOINT"), String::from(raw))]),
            cwd: None,
            protocol: None,
            mcp_servers: None,
            ..Default::default()
        };
        let err = validate_agent_server("gh", &server).expect_err("embedded token rejected");
        assert!(err.contains("agents.servers.gh.env.ENDPOINT"), "field path: {err}");
        assert!(
            err.contains("exact `secret://<name>` reference"),
            "failure names the exact-reference rule: {err}"
        );
        assert!(
            merge_agent_server("gh", &server, None, ConfigLayerKind::Ancestor).is_err(),
            "merge revalidates"
        );
    }
}
#[test]
fn agent_env_literals_without_the_prefix_stay_literal() {
    let server = AgentServerToml {
        label: None,
        command: Some(String::from("agent-bin")),
        args: None,
        env: BTreeMap::from([
            (String::from("ENDPOINT"), String::from("https://api.example.com/v1")),
            (String::from("NOTE"), String::from("secretive but not a reference")),
        ]),
        cwd: None,
        protocol: None,
        mcp_servers: None,
        ..Default::default()
    };
    let resolved =
        merge_agent_server("gh", &server, None, ConfigLayerKind::Ancestor).expect("literals");
    assert_eq!(resolved.env.get("ENDPOINT").expect("literal").raw, "https://api.example.com/v1");
    assert_eq!(resolved.env.get("NOTE").expect("literal").raw, "secretive but not a reference");
    assert_eq!(resolved.env.get("ENDPOINT").expect("literal").layer, ConfigLayerKind::Ancestor);
}
#[test]
fn config_show_preserves_secret_reference_text() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    write_config_layer(&env, ConfigLayerKind::UserXdg, AGENT_REF_TOML);

    let document = toml::to_string_pretty(&resolved_config_with_env(None, &env)).unwrap();
    assert!(
        document.contains("secret://openrouter-api-key"),
        "config show exposes the reference, never the plaintext: {document}"
    );
    assert!(!document.contains("sk-live"), "no resolved plaintext in show output");
}
#[test]
fn project_config_refines_enabled_agents_while_defaults_stay_unconfigured() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    let project = env.cwd.join("project");
    let file = project.join("main.rs");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(env.config_dir.as_ref().unwrap().join("ee")).unwrap();

    // Built-in defaults keep agents enabled but configure no server.
    let defaults = load_config_with_env(Some(&file), &env);
    assert!(defaults.agents.enabled);
    assert!(defaults.agents.servers.is_empty());

    // User layer defines an agent server but never enables agents mode.
    std::fs::write(
        env.config_dir.as_ref().unwrap().join("ee").join("config.toml"),
        "[agents.servers.user-agent]\ncommand = \"user-agent\"\n",
    )
    .unwrap();

    // Project-local `.ee.toml` enables agents and refines the server.
    std::fs::write(
            project.join(".ee.toml"),
            "[agents]\nenabled = true\ndefault_agent = \"user-agent\"\n\n[agents.servers.user-agent]\ncommand = \"user-agent\"\nargs = [\"--stdio\"]\n",
        )
        .unwrap();

    let settings = load_config_with_env(Some(&file), &env);
    assert!(settings.agents.enabled);
    assert_eq!(settings.agents.default_agent.as_deref(), Some("user-agent"));
    let agent = settings.agents.servers.get("user-agent").unwrap();
    assert_eq!(agent.command, "user-agent");
    assert_eq!(agent.args, vec!["--stdio"]);
}
#[test]
fn validate_config_file_rejects_empty_agent_command() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(".ee.toml");
    std::fs::write(&path, "[agents.servers.broken]\ncommand = \"\"\n").unwrap();

    let error = validate_config_file(&path).unwrap_err();

    assert!(error.contains("Config validation error"));
    assert!(error.contains("agents server `broken`"));
    assert!(error.contains("command must not be empty"));
}
// Agent `env` documentation exposes the `secret://<name>` reference
// syntax and its user-global-only resolution boundary (phase 5)
// without changing the config shape.
// Serialize back through the full document shape: the resolved
// document carries the proxy flag.
#[test]
fn merged_config_document_keeps_agents_enabled_without_config() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();

    let text = toml::to_string_pretty(&resolved_config_with_env(None, &env)).unwrap();

    assert!(text.contains("enabled = true"));
    assert!(text.contains("[mcp.proxy]"), "proxy defaults on with agents mode: {text}");
}
#[test]
fn rubber_duck_defaults_enable_one_auto_critic() {
    let settings = RubberDuckSettings::default();
    assert!(settings.enabled);
    assert_eq!(settings.target, RubberDuckTarget::Auto);
    assert_eq!(settings.timeout_ms, None);
}

#[test]
fn rubber_duck_target_parses_only_auto_agent_and_model() {
    assert_eq!(RubberDuckTarget::parse("auto").unwrap(), RubberDuckTarget::Auto);
    assert_eq!(
        RubberDuckTarget::parse("agent:codex").unwrap(),
        RubberDuckTarget::Agent(String::from("codex"))
    );
    assert_eq!(
        RubberDuckTarget::parse("model:openai/gpt-5").unwrap(),
        RubberDuckTarget::Model(String::from("openai/gpt-5"))
    );
    for invalid in ["", "agent:", "model:", "agentx:codex", "codex", "model:two words"] {
        assert!(RubberDuckTarget::parse(invalid).is_err(), "{invalid:?} must fail closed");
    }

    let zero_timeout = RubberDuckToml { timeout_ms: Some(0), ..Default::default() };
    assert!(validate_rubber_duck_toml(&zero_timeout).is_err());
    let bad_target =
        RubberDuckToml { target: Some(String::from("other:codex")), ..Default::default() };
    assert!(validate_rubber_duck_toml(&bad_target).is_err());
}

#[test]
fn rubber_duck_config_retires_legacy_keys_and_roundtrips_target() {
    let legacy = toml::from_str::<RubberDuckToml>(
        "internal_model_id = \"critic-model\"\nexternal_agent_id = \"critic-agent\"\n",
    );
    assert!(legacy.is_err(), "the retired backend keys are rejected, not aliased");

    let patch = RubberDuckToml {
        enabled: Some(true),
        target: Some(String::from("model:openai/gpt-5")),
        timeout_ms: Some(5000),
    };
    let settings = merge_rubber_duck(&RubberDuckSettings::default(), &patch).unwrap();
    assert!(settings.enabled);
    assert_eq!(settings.target, RubberDuckTarget::Model(String::from("openai/gpt-5")));
    assert_eq!(settings.timeout_ms, Some(5000));
}

#[test]
fn rubber_duck_workspace_layer_supersedes_inherited_user_target() {
    let user: EeToml =
        toml::from_str("[agents.rubber_duck]\ntarget = \"model:openai/gpt-5\"\n").unwrap();
    let workspace: EeToml =
        toml::from_str("[agents.rubber_duck]\ntarget = \"agent:workspace-critic\"\n").unwrap();
    let mut settings = EditorSettings::default();
    settings.merge_toml(&user, ConfigLayerKind::UserXdg);
    settings.merge_toml(&workspace, ConfigLayerKind::Ancestor);

    assert_eq!(
        settings.agents.rubber_duck.target,
        RubberDuckTarget::Agent(String::from("workspace-critic")),
        "a higher-priority layer replaces the inherited target outright"
    );
}

#[test]
fn rubber_duck_legacy_layer_fails_closed() {
    let legacy = toml::from_str::<EeToml>(
        "[agents.rubber_duck]\nmode = \"manual\"\ninternal_model_id = \"rubber_duck\"\n",
    );

    assert!(legacy.is_err(), "a layer carrying retired keys must not silently resurrect them");
}
#[test]
fn typed_provider_runtime_settings_merge_validate_and_round_trip() {
    let raw: EeToml = toml::from_str(
        r#"
[agents]
worktree_isolation = true
keep_worktrees = true

[agents.servers.provider]
command = "ee-agent-openrouter"
model = "test/model"
base_url = "https://example.test/v1"
compaction_mode = "auto"
timeout_ms = 1000
headers_timeout_ms = 2000
chunk_timeout_ms = 3000
retry_max_attempts = 4
retry_base_delay_ms = 100
retry_max_delay_ms = 2000

[agents.servers.provider.models."test/model"]
disabled = true
variant = "high"
headers = { x-route = "test" }

[agents.servers.provider.models."test/model".body]
reasoning = { effort = "high" }
"#,
    )
    .unwrap();
    let mut settings = EditorSettings::default();
    settings.merge_toml(&raw, ConfigLayerKind::UserXdg);

    assert_eq!(settings.agents.worktree_isolation, Some(true));
    assert_eq!(settings.agents.keep_worktrees, Some(true));
    let runtime = &settings.agents.servers.get("provider").expect("server").runtime;
    assert_eq!(runtime.model.as_deref(), Some("test/model"));
    assert_eq!(runtime.base_url.as_deref(), Some("https://example.test/v1"));
    assert_eq!(runtime.compaction_mode.as_deref(), Some("auto"));
    assert_eq!(runtime.timeout_ms, Some(1000));
    assert_eq!(runtime.retry_max_attempts, Some(4));
    assert_eq!(runtime.retry_base_delay_ms, Some(100));
    assert_eq!(runtime.retry_max_delay_ms, Some(2000));
    let model = runtime.model_overrides.get("test/model").expect("typed model override");
    assert_eq!(model.disabled, Some(true));
    assert_eq!(model.variant.as_deref(), Some("high"));
    assert_eq!(model.headers.get("x-route").map(String::as_str), Some("test"));
    assert_eq!(
        model.body.as_ref().and_then(|body| body.pointer("/reasoning/effort")),
        Some(&serde_json::json!("high"))
    );

    let toml = agents_settings_to_toml(&settings.agents).expect("settings serialize");
    assert_eq!(toml.worktree_isolation, Some(true));
    let server = toml.servers.get("provider").expect("typed server");
    assert_eq!(server.model.as_deref(), Some("test/model"));
    assert_eq!(server.base_url.as_deref(), Some("https://example.test/v1"));
    assert_eq!(server.compaction_mode, Some(AgentCompactionModeToml::Auto));
    assert_eq!(server.retry_max_delay_ms, Some(2000));
    let model =
        server.models.as_ref().and_then(|models| models.get("test/model")).expect("typed model");
    assert_eq!(model.disabled, Some(true));
    assert_eq!(model.variant.as_deref(), Some("high"));
    assert_eq!(model.headers.get("x-route").map(String::as_str), Some("test"));
}

#[test]
fn worktree_isolation_is_host_global_only() {
    let raw: EeToml =
        toml::from_str("[agents]\nworktree_isolation = false\nkeep_worktrees = false\n").unwrap();
    let mut settings = EditorSettings::default();
    settings.merge_toml(&raw, ConfigLayerKind::UserXdg);
    assert_eq!(settings.agents.worktree_isolation, Some(false));

    let workspace: EeToml = toml::from_str("[agents]\nworktree_isolation = true\n").unwrap();
    settings.merge_toml(&workspace, ConfigLayerKind::Ancestor);
    assert_eq!(
        settings.agents.worktree_isolation,
        Some(false),
        "a repository layer cannot enable host-global process behavior"
    );
}

#[test]
fn validate_config_file_rejects_invalid_typed_runtime_settings() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(".ee.toml");
    for (body, expected) in [
        (
            "[agents.servers.provider]\ncommand = \"agent\"\nbase_url = \"ftp://example.test\"\n",
            "base_url must use http or https",
        ),
        (
            "[agents.servers.provider]\ncommand = \"agent\"\nbase_url = \"https://user:pass@example.test\"\n",
            "must not embed credentials",
        ),
        (
            "[agents.servers.provider]\ncommand = \"agent\"\ntimeout_ms = 0\n",
            "timeout_ms must be at least 1",
        ),
        (
            "[agents.servers.provider]\ncommand = \"agent\"\nretry_base_delay_ms = 500\nretry_max_delay_ms = 100\n",
            "must not exceed retry_max_delay_ms",
        ),
        (
            "[agents.servers.provider]\ncommand = \"agent\"\ncompaction_mode = \"fast\"\n",
            "unknown variant",
        ),
    ] {
        std::fs::write(&path, body).unwrap();
        let error = validate_config_file(&path).unwrap_err();
        assert!(error.contains(expected), "{body} => {error}");
    }
}

#[test]
fn setup_moves_builtin_provider_env_into_typed_runtime_and_mirrors_classifier() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    std::fs::create_dir_all(env.config_dir.as_ref().unwrap().join("ee")).unwrap();
    let values = BTreeMap::from([
        (String::from("OPENCODE_MODEL"), String::from("gpt-5.5")),
        (String::from("OPENCODE_TIMEOUT_MS"), String::from("1500")),
        (String::from("OPENCODE_RETRY_MAX_ATTEMPTS"), String::from("3")),
        (String::from("OPENCODE_RETRY_BASE_DELAY_MS"), String::from("250")),
        (String::from("OPENCODE_RETRY_MAX_DELAY_MS"), String::from("10000")),
        (String::from("EE_APPROVAL_CLASSIFIER"), String::from("auto")),
        (String::from("EE_APPROVAL_CLASSIFIER_MODEL"), String::from("rubber_duck")),
        (String::from("OPENCODE_SURFACE"), String::from("zen")),
    ]);
    let path = configure_global_agent_server_with_env(
        "opencode",
        Path::new("/home/example/.local/bin/ee-agent-opencode"),
        &[],
        &values,
        true,
        None,
        &env,
    )
    .expect("configure built-in agent");
    let document: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let server = &document["agents"]["servers"]["opencode"];
    assert_eq!(server["model"].as_str(), Some("gpt-5.5"));
    assert_eq!(server["timeout_ms"].as_integer(), Some(1500));
    assert_eq!(server["retry_max_attempts"].as_integer(), Some(3));
    assert_eq!(server["retry_base_delay_ms"].as_integer(), Some(250));
    assert_eq!(server["retry_max_delay_ms"].as_integer(), Some(10000));
    assert!(!server["env"].as_table().unwrap().contains_key("OPENCODE_MODEL"));
    assert!(!server["env"].as_table().unwrap().contains_key("OPENCODE_TIMEOUT_MS"));
    assert_eq!(
        server["env"]["OPENCODE_SURFACE"].as_str(),
        Some("zen"),
        "non-runtime provider env stays in the launch environment"
    );
    assert_eq!(document["agents"]["approval"]["classifier"].as_str(), Some("auto"));
    assert_eq!(document["agents"]["approval"]["classifier_model"].as_str(), Some("rubber_duck"));
    assert_eq!(
        server["env"]["EE_APPROVAL_CLASSIFIER"].as_str(),
        Some("auto"),
        "the server env remains the capability marker for the typed policy"
    );
}

#[test]
fn setup_keeps_external_agent_env_and_typed_fields_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    std::fs::create_dir_all(env.config_dir.as_ref().unwrap().join("ee")).unwrap();
    let values = BTreeMap::from([(String::from("OPENROUTER_MODEL"), String::from("x/y"))]);
    let path = configure_global_agent_server_with_env(
        "external",
        Path::new("/home/example/bin/custom-agent"),
        &[],
        &values,
        true,
        None,
        &env,
    )
    .expect("configure external agent");
    let document: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let server = &document["agents"]["servers"]["external"];
    assert_eq!(server["env"]["OPENROUTER_MODEL"].as_str(), Some("x/y"));
    assert!(server.get("model").is_none());
}

#[test]
fn rubber_duck_resolution_degrades_unknown_optional_agent_only() {
    let settings = RubberDuckSettings {
        target: RubberDuckTarget::Agent(String::from("missing")),
        ..RubberDuckSettings::default()
    };
    let resolved = settings.resolve_backend_policy(&BTreeSet::from(["root".into()])).unwrap();
    assert!(resolved.unavailable.is_some());
    assert!(!resolved.critic_available());
}

#[test]
fn rubber_duck_resolution_maps_auto_model_and_disabled_targets() {
    let auto = RubberDuckSettings::default()
        .resolve_backend_policy(&BTreeSet::from(["root".into()]))
        .unwrap();
    assert!(auto.critic_available());
    assert!(auto.config.backend.is_none());

    let model = RubberDuckSettings {
        target: RubberDuckTarget::Model(String::from("openai/gpt-5")),
        timeout_ms: Some(5000),
        ..RubberDuckSettings::default()
    }
    .resolve_backend_policy(&BTreeSet::new())
    .unwrap();
    assert!(model.critic_available());
    assert_eq!(model.config.timeout, Some(std::time::Duration::from_millis(5000)));

    let disabled = RubberDuckSettings {
        enabled: false,
        target: RubberDuckTarget::Agent(String::from("missing")),
        ..RubberDuckSettings::default()
    }
    .resolve_backend_policy(&BTreeSet::new())
    .unwrap();
    assert!(!disabled.critic_available());
    assert!(disabled.unavailable.is_none(), "a disabled critic never degrades root operation");
}
#[test]
fn agent_setup_writes_complete_server_to_global_config_only() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    let config_dir = env.config_dir.as_ref().expect("test config directory");
    std::fs::create_dir_all(config_dir.join("ee")).unwrap();
    std::fs::write(
        config_dir.join("ee").join("config.toml"),
        "wrap_lines = true\n[agents.servers.existing]\ncommand = \"existing-agent\"\n",
    )
    .unwrap();
    let values = BTreeMap::from([
        (
            String::from("OPENROUTER_API_KEY"),
            String::from("secret://agent.openrouter.OPENROUTER_API_KEY"),
        ),
        (String::from("OPENROUTER_MODEL"), String::from("example/model")),
        (String::from("OPENROUTER_MAX_ITERATIONS"), String::from("32")),
    ]);

    let path = configure_global_agent_server_with_env(
        "openrouter",
        Path::new("/home/example/.local/bin/ee-agent-openrouter"),
        &[String::from("--stdio")],
        &values,
        true,
        None,
        &env,
    )
    .expect("configure global agent");
    let document: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();

    assert_eq!(path, config_dir.join("ee").join("config.toml"));
    assert!(!env.cwd.join(".ee.toml").exists());
    assert_eq!(document["wrap_lines"].as_bool(), Some(true));
    assert_eq!(document["agents"]["enabled"].as_bool(), Some(true));
    assert_eq!(document["agents"]["default_agent"].as_str(), Some("openrouter"));
    assert_eq!(
        document["agents"]["servers"]["openrouter"]["command"].as_str(),
        Some("/home/example/.local/bin/ee-agent-openrouter")
    );
    assert_eq!(
        document["agents"]["servers"]["openrouter"]["args"],
        toml::Value::Array(vec![toml::Value::String(String::from("--stdio"))])
    );
    assert_eq!(
        document["agents"]["servers"]["openrouter"]["env"]["OPENROUTER_API_KEY"].as_str(),
        Some("secret://agent.openrouter.OPENROUTER_API_KEY")
    );
    assert_eq!(
        document["agents"]["servers"]["openrouter"]["model"].as_str(),
        Some("example/model"),
        "built-in provider runtime settings are typed"
    );
    assert!(
        !document["agents"]["servers"]["openrouter"]["env"]
            .as_table()
            .unwrap()
            .contains_key("OPENROUTER_MODEL"),
        "typed settings leave no duplicate provider-prefixed env"
    );
    assert_eq!(
        document["agents"]["servers"]["openrouter"]["env"]["OPENROUTER_MAX_ITERATIONS"].as_str(),
        Some("32")
    );
    assert_eq!(
        document["agents"]["servers"]["existing"]["command"].as_str(),
        Some("existing-agent")
    );
}
#[test]
fn agent_setup_local_scope_writes_secret_references_into_workspace_config() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    std::fs::create_dir_all(env.config_dir.as_ref().unwrap().join("ee")).unwrap();

    let path = configure_agent_server_with_env(
        ConfigScope::Local,
        "openrouter",
        Path::new("/home/example/.local/bin/ee-agent-openrouter"),
        &[String::from("--stdio")],
        &BTreeMap::from([
            (String::from("OPENROUTER_MODEL"), String::from("example/model")),
            (
                String::from("OPENROUTER_API_KEY"),
                String::from("secret://agent.openrouter.OPENROUTER_API_KEY"),
            ),
        ]),
        AgentConfigWriteOptions { make_default: true, cwd: None },
        &env,
    )
    .expect("configure workspace agent");

    assert_eq!(path, env.cwd.join(".ee.toml"));
    let workspace: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(workspace["agents"]["enabled"].as_bool(), Some(true));
    assert_eq!(workspace["agents"]["default_agent"].as_str(), Some("openrouter"));
    assert_eq!(
        workspace["agents"]["servers"]["openrouter"]["command"].as_str(),
        Some("/home/example/.local/bin/ee-agent-openrouter")
    );
    assert_eq!(
        workspace["agents"]["servers"]["openrouter"]["env"]["OPENROUTER_API_KEY"].as_str(),
        Some("secret://agent.openrouter.OPENROUTER_API_KEY"),
        "workspace config carries the reference; the value stays in the vault"
    );
    assert_eq!(
        workspace["agents"]["servers"]["openrouter"]["model"].as_str(),
        Some("example/model")
    );
    assert!(
        !workspace["agents"]["servers"]["openrouter"]["env"]
            .as_table()
            .unwrap()
            .contains_key("OPENROUTER_MODEL"),
        "the model moved out of the raw env map"
    );
    assert!(
        !env.config_dir.as_ref().unwrap().join("ee").join("config.toml").exists(),
        "workspace-scope setup no longer needs a user-layer patch"
    );

    // Merged settings keep the reference with workspace provenance so the
    // workspace trust gate applies at resolve time.
    let settings = load_for(&env);
    let server = settings.agents.servers.get("openrouter").expect("merged server");
    assert_eq!(server.command, "/home/example/.local/bin/ee-agent-openrouter");
    let api_key = server.env.get("OPENROUTER_API_KEY").expect("env value");
    assert_eq!(api_key.raw, "secret://agent.openrouter.OPENROUTER_API_KEY");
    assert_eq!(api_key.layer, ConfigLayerKind::Ancestor);
    assert_eq!(
        server.env.get("OPENROUTER_MODEL").map(|value| value.raw.as_str()),
        None,
        "the model is typed, not raw env"
    );
    assert_eq!(server.runtime.model.as_deref(), Some("example/model"));
}
#[test]
fn agent_setup_local_scope_without_secrets_writes_only_workspace_config() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    std::fs::create_dir_all(env.config_dir.as_ref().unwrap().join("ee")).unwrap();
    let values = BTreeMap::from([(String::from("MODEL"), String::from("example/model"))]);

    let path = configure_agent_server_with_env(
        ConfigScope::Local,
        "helper",
        Path::new("/home/example/.local/bin/ee-agent-helper"),
        &[],
        &values,
        AgentConfigWriteOptions { make_default: true, cwd: None },
        &env,
    )
    .expect("configure workspace agent");

    assert_eq!(path, env.cwd.join(".ee.toml"));
    assert!(
        !env.config_dir.as_ref().unwrap().join("ee").join("config.toml").exists(),
        "no secret refs, no user-layer write"
    );
}
#[test]
fn configure_agent_server_writes_and_preserves_cwd() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    std::fs::create_dir_all(env.config_dir.as_ref().unwrap().join("ee")).unwrap();

    let path = configure_agent_server_with_env(
        ConfigScope::Local,
        "helper",
        Path::new("/home/example/.local/bin/ee-agent-helper"),
        &[],
        &BTreeMap::new(),
        AgentConfigWriteOptions { make_default: true, cwd: Some(Path::new("/tmp/agent-cwd")) },
        &env,
    )
    .expect("configure with cwd");
    let document: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(document["agents"]["servers"]["helper"]["cwd"].as_str(), Some("/tmp/agent-cwd"));

    configure_agent_server_with_env(
        ConfigScope::Local,
        "helper",
        Path::new("/home/example/.local/bin/ee-agent-helper"),
        &[],
        &BTreeMap::new(),
        AgentConfigWriteOptions { make_default: false, cwd: None },
        &env,
    )
    .expect("reconfigure without cwd");
    let document: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        document["agents"]["servers"]["helper"]["cwd"].as_str(),
        Some("/tmp/agent-cwd"),
        "a reconfigure without --cwd must not wipe the existing value"
    );
}

#[test]
fn critic_agent_setup_keeps_the_primary_default_agent() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    std::fs::create_dir_all(env.config_dir.as_ref().unwrap().join("ee")).unwrap();

    configure_agent_server_with_env(
        ConfigScope::Local,
        "agent",
        Path::new("/home/example/.local/bin/ee-agent-opencode"),
        &[],
        &BTreeMap::new(),
        AgentConfigWriteOptions { make_default: true, cwd: None },
        &env,
    )
    .expect("configure primary agent");

    let path = configure_agent_server_with_env(
        ConfigScope::Local,
        "critic",
        Path::new("/home/example/.local/bin/ee-agent-opencode"),
        &[],
        &BTreeMap::new(),
        AgentConfigWriteOptions { make_default: false, cwd: None },
        &env,
    )
    .expect("configure critic agent");

    let workspace: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(workspace["agents"]["default_agent"].as_str(), Some("agent"));
    assert_eq!(
        workspace["agents"]["servers"]["critic"]["command"].as_str(),
        Some("/home/example/.local/bin/ee-agent-opencode")
    );
}

#[test]
fn agent_setup_preserves_explicit_protocol_and_defaults_new_servers_to_auto() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    std::fs::create_dir_all(env.config_dir.as_ref().unwrap().join("ee")).unwrap();
    std::fs::write(
        env.cwd.join(".ee.toml"),
        "[agents.servers.helper]\ncommand = \"old\"\nprotocol = \"v2\"\n",
    )
    .unwrap();

    configure_agent_server_with_env(
        ConfigScope::Local,
        "helper",
        Path::new("/home/example/.local/bin/ee-agent-helper"),
        &[],
        &BTreeMap::new(),
        AgentConfigWriteOptions { make_default: false, cwd: None },
        &env,
    )
    .expect("reconfigure helper agent");
    let workspace: toml::Value =
        toml::from_str(&std::fs::read_to_string(env.cwd.join(".ee.toml")).unwrap()).unwrap();
    assert_eq!(
        workspace["agents"]["servers"]["helper"]["protocol"].as_str(),
        Some("v2"),
        "re-running setup must keep an explicit protocol override"
    );

    configure_agent_server_with_env(
        ConfigScope::Local,
        "fresh",
        Path::new("/home/example/.local/bin/ee-agent-fresh"),
        &[],
        &BTreeMap::new(),
        AgentConfigWriteOptions { make_default: false, cwd: None },
        &env,
    )
    .expect("configure fresh agent");
    let workspace: toml::Value =
        toml::from_str(&std::fs::read_to_string(env.cwd.join(".ee.toml")).unwrap()).unwrap();
    assert_eq!(
        workspace["agents"]["servers"]["fresh"]["protocol"].as_str(),
        Some("auto"),
        "new setup entries must make auto-negotiation explicit"
    );
}

#[test]
fn rubber_duck_setup_writes_enabled_and_target_to_chosen_scope() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();

    let target = RubberDuckTarget::Agent(String::from("claude-code"));
    let path = configure_rubber_duck_with_env(ConfigScope::Local, true, &target, None, &env)
        .expect("configure local rubber duck");

    assert_eq!(path, env.cwd.join(".ee.toml"));
    let document: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(document["agents"]["rubber_duck"]["enabled"].as_bool(), Some(true));
    assert_eq!(document["agents"]["rubber_duck"]["target"].as_str(), Some("agent:claude-code"));
    for legacy in [
        "mode",
        "external_agent_id",
        "max_calls",
        "max_context_bytes",
        "max_output_bytes",
        "internal_model_id",
    ] {
        assert!(document["agents"]["rubber_duck"].get(legacy).is_none(), "{legacy} removed");
    }
}

#[test]
fn rubber_duck_reconfigure_removes_retired_keys_and_roundtrips() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();
    std::fs::write(
        env.cwd.join(".ee.toml"),
        "[agents.rubber_duck]\nmode = \"manual\"\nexternal_agent_id = \"old\"\nmax_calls = 2\n",
    )
    .unwrap();

    let target = RubberDuckTarget::Model(String::from("openai/gpt-5"));
    configure_rubber_duck_with_env(ConfigScope::Local, true, &target, Some(5000), &env)
        .expect("write unified config");

    let document: toml::Value =
        toml::from_str(&std::fs::read_to_string(env.cwd.join(".ee.toml")).unwrap()).unwrap();
    assert_eq!(document["agents"]["rubber_duck"]["target"].as_str(), Some("model:openai/gpt-5"));
    assert_eq!(document["agents"]["rubber_duck"]["timeout_ms"].as_integer(), Some(5000));
    for legacy in ["mode", "external_agent_id", "max_calls"] {
        assert!(
            document["agents"]["rubber_duck"].get(legacy).is_none(),
            "the retired `{legacy}` key must be removed on upgrade"
        );
    }

    let settings = load_for(&env);
    assert!(settings.agents.rubber_duck.enabled);
    assert_eq!(settings.agents.rubber_duck.target, target);
    assert_eq!(settings.agents.rubber_duck.timeout_ms, Some(5000));
}

#[test]
fn rubber_duck_setup_rejects_invalid_target() {
    let temp = tempfile::tempdir().unwrap();
    let env = test_config_environment(temp.path());
    std::fs::create_dir_all(env.cwd.as_path()).unwrap();

    let error = configure_rubber_duck_with_env(
        ConfigScope::Local,
        true,
        &RubberDuckTarget::Agent(String::from("two words")),
        None,
        &env,
    )
    .expect_err("invalid target rejected");
    assert!(error.contains("without whitespace"), "{error}");
}

#[test]
fn agent_protocol_is_validated_merged_and_serialized() {
    let v2 = AgentServerToml {
        command: Some(String::from("agent-bin")),
        protocol: Some(String::from("v2")),
        ..Default::default()
    };
    let merged = merge_agent_server("gh", &v2, None, ConfigLayerKind::UserXdg)
        .expect("v2 protocol accepted");
    assert_eq!(merged.protocol, AgentProtocol::V2);

    // A later layer that omits the field inherits the earlier selection.
    let update =
        AgentServerToml { command: Some(String::from("agent-bin-2")), ..Default::default() };
    let merged = merge_agent_server("gh", &update, Some(&merged), ConfigLayerKind::UserXdg)
        .expect("inherited protocol");
    assert_eq!(merged.protocol, AgentProtocol::V2);

    let invalid = AgentServerToml {
        command: Some(String::from("agent-bin")),
        protocol: Some(String::from("v3")),
        ..Default::default()
    };
    let error = merge_agent_server("gh", &invalid, None, ConfigLayerKind::UserXdg)
        .expect_err("unknown protocol rejected");
    assert!(error.contains("agents.servers.gh.protocol"), "field path: {error}");

    let mut settings = AgentsSettings::default();
    settings.servers.insert(String::from("gh"), merged);
    let toml = agents_settings_to_toml(&settings).expect("settings serialize");
    assert_eq!(toml.servers["gh"].protocol.as_deref(), Some("v2"));
}

#[test]
fn agent_protocol_defaults_to_auto_and_parses_case_insensitively() {
    assert_eq!(AgentProtocol::default(), AgentProtocol::Auto);
    assert_eq!(AgentProtocol::parse("auto").unwrap(), AgentProtocol::Auto);
    assert_eq!(AgentProtocol::parse("AUTO").unwrap(), AgentProtocol::Auto);
    assert_eq!(AgentProtocol::parse("v1").unwrap(), AgentProtocol::V1);
    assert_eq!(AgentProtocol::parse(" v2 ").unwrap(), AgentProtocol::V2);
    assert_eq!(AgentProtocol::parse("V2").unwrap(), AgentProtocol::V2);
    assert!(AgentProtocol::parse("3").is_err());
}

#[test]
fn agent_protocol_serializes_explicit_selection_and_omits_auto() {
    let v1 = AgentServerToml {
        command: Some(String::from("agent-bin")),
        protocol: Some(String::from("v1")),
        ..Default::default()
    };
    let merged = merge_agent_server("v1-agent", &v1, None, ConfigLayerKind::UserXdg)
        .expect("v1 protocol accepted");
    let mut settings = AgentsSettings::default();
    settings.servers.insert(String::from("v1-agent"), merged);
    let toml = agents_settings_to_toml(&settings).expect("settings serialize");
    assert_eq!(toml.servers["v1-agent"].protocol.as_deref(), Some("v1"));

    let auto = AgentServerToml {
        command: Some(String::from("agent-bin")),
        protocol: Some(String::from("auto")),
        ..Default::default()
    };
    let merged = merge_agent_server("auto-agent", &auto, None, ConfigLayerKind::UserXdg)
        .expect("auto protocol accepted");
    assert_eq!(merged.protocol, AgentProtocol::Auto);
    let mut settings = AgentsSettings::default();
    settings.servers.insert(String::from("auto-agent"), merged);
    let toml = agents_settings_to_toml(&settings).expect("settings serialize");
    assert_eq!(toml.servers["auto-agent"].protocol, None);
}
