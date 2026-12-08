//! `ee trust`: one status command across every host-local trust store.
//!
//! Bare `ee trust` and `ee trust status` print the same unified
//! picture: the workspace decision, terminal execution grants, safe-read
//! profiles, built-in and external MCP server grants (with a config-missing
//! drift flag), ACP permission rules, alignment and classifier state, the
//! sandbox backend and policy, and the configured read-only modes, followed
//! by the exact command that changes each line. The report is collected by
//! [`crate::effective_authority`] and shared with the in-editor
//! `/permissions` summary.

use std::fmt::Write as _;
use std::io;
use std::path::Path;
use std::time::SystemTime;

use crate::config::EditorSettings;
use crate::effective_authority::{
    self, AuthorityInputs, ClassifierMode, EffectiveAuthority, McpAuthorityGrant,
};
use crate::mcp_trust::McpTrustStore;
use crate::policy::{TrustRule, TrustStore};
use crate::workspace_trust::WorkspaceTrustStore;

/// `ee trust` / `ee trust status` entry point.
pub(crate) fn cmd_trust_overview(json: bool) -> io::Result<()> {
    let workspace = crate::workspace_trust::workspace_root_for_cli()?;
    let state_dir = crate::logs::state_dir().ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "cannot resolve the user state directory")
    })?;
    let settings = crate::config::load_config(None);
    let probe = ee_sandbox::cached_probe();
    let overview = collect_at(StatusInputs {
        state_dir: &state_dir,
        workspace_root: &workspace,
        settings: &settings,
        sandbox_backend: &probe.summary(),
        sandbox_available: probe.available,
        acp_config_dir: crate::config::xi_core_config_dir().as_deref(),
        process_classifier: effective_authority::process_classifier(),
    })?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&overview)
                .map_err(|error| io::Error::other(error.to_string()))?
        );
        return Ok(());
    }
    print!("{}", render(&overview));
    Ok(())
}

/// Inputs for one status collection.
struct StatusInputs<'a> {
    state_dir: &'a Path,
    workspace_root: &'a Path,
    settings: &'a EditorSettings,
    sandbox_backend: &'a str,
    sandbox_available: bool,
    acp_config_dir: Option<&'a Path>,
    process_classifier: ClassifierMode,
}

/// Collects the whole picture from the host-local stores under one explicit
/// state directory, so tests stay isolated from real user state.
fn collect_at(input: StatusInputs<'_>) -> io::Result<EffectiveAuthority> {
    let decision_store =
        WorkspaceTrustStore::at(input.state_dir, input.workspace_root).map_err(io::Error::other)?;
    let decision = decision_store.decision().map_err(io::Error::other)?;
    let terminal = decision_store.terminal_execution().unwrap_or(false);
    let terminal_unrestricted = decision_store.terminal_execution_unrestricted().unwrap_or(false);

    let rules_store =
        TrustStore::at(input.state_dir, input.workspace_root).map_err(io::Error::other)?;
    if let Some(config_dir) = input.acp_config_dir {
        match crate::acp_permissions::import_legacy_agent_permissions(
            &rules_store,
            Some(config_dir),
            SystemTime::now(),
        ) {
            Ok(outcome) => {
                if let Some(notice) = outcome.notice {
                    eprintln!("ee: warning: {notice}");
                }
            }
            Err(error) => {
                eprintln!("ee: warning: legacy saved ACP permissions not imported: {error}");
            }
        }
    }
    let document = rules_store.effective_at(SystemTime::now());
    let managed =
        rules_store.load_for_management_at(SystemTime::now()).map_err(io::Error::other)?;
    let legacy_acp_disabled = managed
        .document
        .rules
        .iter()
        .filter(|rule| {
            matches!(rule.untemplated(), TrustRule::AcpPermission(rule) if rule.legacy)
                && managed.state(rule.id()).is_some_and(|state| !state.enabled)
        })
        .count();

    let mcp_store =
        McpTrustStore::at(input.state_dir, input.workspace_root).map_err(io::Error::other)?;
    let grants = mcp_store.load().map_err(io::Error::other)?;

    Ok(effective_authority::collect(AuthorityInputs {
        workspace: input.workspace_root.display().to_string(),
        identity: *rules_store.workspace(),
        decision,
        session_trusted: false,
        terminal,
        terminal_unrestricted,
        effective_rules: &document.rules,
        stored_mcp_grants: grants.grants(),
        settings: &input.settings.agents,
        mcp_servers: &input.settings.mcp.servers,
        legacy_acp_disabled,
        sandbox_backend: input.sandbox_backend.to_string(),
        sandbox_available: input.sandbox_available,
        session_approvals: Vec::new(),
        active_modes: Vec::new(),
        process_classifier: input.process_classifier,
        store_path: rules_store.path().to_path_buf(),
        workspace_secret_refs: crate::secrets::resolve::workspace_secret_references(input.settings)
            .len(),
        workspace_plugins: crate::plugins_cmd::workspace_plugin_manifest_count(
            input.workspace_root,
        ),
        workspace_grammar_overrides: crate::config::workspace_runtime_language_override_count(None),
        additional_workspace_dirs: 0,
    }))
}

/// Renders the collected overview, including the exact commands that change
/// each line. Every command printed here must parse against the current
/// clap tree; `tests/commands.rs` pins that contract.
fn render(overview: &EffectiveAuthority) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "agent trust status for {}", overview.workspace);
    let _ = writeln!(text, "workspace: {}", overview.decision);
    let _ = writeln!(
        text,
        "terminal: simple execution {}, unrestricted {}",
        granted_label(overview.terminal),
        granted_label(overview.terminal_unrestricted)
    );
    let _ = writeln!(text, "safe-read profiles: {}", safe_read_label(overview));
    if overview.mcp_grants.is_empty() {
        let _ = writeln!(text, "mcp server grants: (none)");
    } else {
        let _ = writeln!(text, "mcp server grants:");
        for grant in &overview.mcp_grants {
            let _ = writeln!(text, "  {}", mcp_grant_line(grant));
        }
    }
    effective_authority::render_acp_authority(&mut text, overview);
    effective_authority::render_workspace_layers(&mut text, overview);
    let _ = writeln!(text, "approval alignment: {}", overview.alignment);
    effective_authority::render_classifier_authority(&mut text, overview);
    effective_authority::render_mode_authority(&mut text, overview);
    let _ = writeln!(text, "remote permission mode: {}", overview.remote_permission_mode);
    let _ = writeln!(
        text,
        "terminal sandbox backend: {} ({})",
        overview.sandbox_backend,
        if overview.sandbox_available { "available" } else { "unavailable" }
    );
    let _ = writeln!(text, "terminal sandbox policy: {}", overview.terminal_sandbox);
    let _ = writeln!(text, "agent process sandbox: {}", overview.process_sandbox);
    let _ = writeln!(
        text,
        "store: unified trust document {} (sections: decision, rules, mcp grants)",
        overview.store_path.display()
    );
    let _ = writeln!(text, "next:");
    for hint in guidance_lines(overview) {
        let _ = writeln!(text, "  - {hint}");
    }
    text
}

fn safe_read_label(overview: &EffectiveAuthority) -> String {
    if overview.trusted {
        let profiles = overview.auto_profiles.join(", ");
        if profiles.is_empty() {
            "auto (follows workspace trust)".to_string()
        } else {
            format!("auto (follows workspace trust): {profiles}")
        }
    } else if overview.explicit_profiles.is_empty() {
        "none".to_string()
    } else {
        format!("{} (explicit; inert until trusted)", overview.explicit_profiles.join(", "))
    }
}

fn mcp_grant_line(grant: &McpAuthorityGrant) -> String {
    let mut line = format!(
        "server={} origin={} transport={} mode={} tools={}",
        grant.server, grant.origin, grant.transport, grant.mode, grant.tools
    );
    if grant.execute {
        line.push_str(" execute");
    }
    if grant.terminal_unrestricted {
        line.push_str(" terminal-unrestricted");
    }
    if grant.stale {
        line.push_str(" (stale: no config entry)");
    }
    if !grant.effective {
        line.push_str(" (inert: workspace not trusted)");
    }
    line
}

fn granted_label(granted: bool) -> &'static str {
    if granted { "granted" } else { "not granted" }
}

/// The commands that change each status line, in the order the lines print.
fn guidance_lines(overview: &EffectiveAuthority) -> Vec<String> {
    let mut next = Vec::new();
    if !overview.trusted {
        next.push("trust the workspace first: `ee trust workspace grant`".to_string());
    }
    if overview.trusted && !overview.mcp_builtin_effective {
        next.push("cover the built-in ee MCP manifest: `ee agent mcp trust ee`".to_string());
    }
    if overview.trusted && !overview.terminal {
        next.push("optional prompt-free terminal: `ee trust terminal grant`".to_string());
    }
    for grant in overview.mcp_grants.iter().filter(|grant| grant.stale) {
        next.push(format!(
            "remove the stale grant for `{}`: `ee agent mcp revoke {}`",
            grant.server, grant.server
        ));
    }
    next.push("detailed views: `ee trust workspace status` and `ee trust status`".to_string());
    next
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        AgentEnvValue, AgentProtocol, AgentServerSettings, ConfigLayerKind, McpServerSettings,
    };
    use crate::policy::mcp_server_trust::{McpServerGrant, pinned_server_tools};
    use crate::policy::{
        ACP_PERMISSION_IDENTITY_VERSION, AcpPermissionRule, TrustEffect, TrustRule, TrustRuleScope,
        TrustStore,
    };
    use crate::workspace_trust::WorkspaceTrustDecision;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;

    fn workspace_root(base: &Path) -> PathBuf {
        let root = base.join("repo");
        fs::create_dir_all(&root).expect("workspace dir");
        root
    }

    fn collect_default(base: &Path, root: &Path, settings: &EditorSettings) -> EffectiveAuthority {
        collect_at(StatusInputs {
            state_dir: base,
            workspace_root: root,
            settings,
            sandbox_backend: "sandbox ready",
            sandbox_available: true,
            acp_config_dir: None,
            process_classifier: ClassifierMode::Off,
        })
        .expect("collect")
    }

    fn agent_server(env: &[(&str, &str)]) -> AgentServerSettings {
        AgentServerSettings {
            label: None,
            command: "ee-agent-opencode".to_string(),
            args: Vec::new(),
            env: env
                .iter()
                .map(|(key, value)| {
                    ((*key).to_string(), AgentEnvValue::new(ConfigLayerKind::UserXdg, *value))
                })
                .collect(),
            cwd: None,
            protocol: AgentProtocol::V1,
            mcp_servers: None,
            runtime: Default::default(),
        }
    }

    fn external_grant(workspace: crate::policy::WorkspaceIdentity, server: &str) -> McpServerGrant {
        let tool = crate::policy::McpServerToolGrant {
            tool: "query_graph".to_string(),
            category: crate::policy::TrustCategory::Read,
            tool_schema_version: 1,
            unrestricted: false,
            schema_digest: Some(ee_mcp::trust::tool_schema_digest(
                &serde_json::json!({"type": "object"}),
            )),
        };
        let entries = vec![ee_mcp::trust::ManifestEntry {
            name: tool.tool.as_str(),
            schema_digest: tool.schema_digest.as_deref().unwrap_or_default(),
            category: tool.category.as_str(),
        }];
        let manifest = ee_mcp::trust::manifest_digest(&entries).expect("manifest digest");
        let identity = ee_mcp::trust::stdio_transport_identity(
            std::path::Path::new("/usr/bin/atlas"),
            &["--serve".to_string()],
            Some(std::path::Path::new("/work")),
            &[],
        );
        McpServerGrant::new_external(
            "mcp_server_external".to_string(),
            workspace,
            server.to_string(),
            identity,
            "2026-12-02T00:00:00Z".to_string(),
            vec![tool],
            manifest,
        )
        .expect("external grant")
    }

    #[test]
    fn legacy_global_acp_file_imports_once_as_disabled_rows() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path());
        let base = temp.path().join("state");
        let config = temp.path().join("config").join("ee");
        fs::create_dir_all(&config).unwrap();
        let legacy_path = config.join("agent-permissions.json");
        fs::write(
            &legacy_path,
            r#"{"rules":[{"action":"bash","resource":"cargo test","effect":"allow"}]}"#,
        )
        .unwrap();
        WorkspaceTrustStore::at(&base, &root)
            .expect("decision store")
            .set_decision(WorkspaceTrustDecision::Trusted)
            .expect("trusted");

        let overview = collect_at(StatusInputs {
            state_dir: &base,
            workspace_root: &root,
            settings: &EditorSettings::default(),
            sandbox_backend: "sandbox ready",
            sandbox_available: true,
            acp_config_dir: Some(&config),
            process_classifier: ClassifierMode::Off,
        })
        .expect("collect");
        assert_eq!(overview.legacy_acp_disabled, 1);
        assert!(overview.acp_saved.rules.is_empty());
        assert!(!legacy_path.exists(), "legacy file is imported once then removed");
        let text = render(&overview);
        assert!(text.contains("acp legacy import: 1 disabled row(s)"), "{text}");

        let second = collect_at(StatusInputs {
            state_dir: &base,
            workspace_root: &root,
            settings: &EditorSettings::default(),
            sandbox_backend: "sandbox ready",
            sandbox_available: true,
            acp_config_dir: Some(&config),
            process_classifier: ClassifierMode::Off,
        })
        .expect("collect");
        assert_eq!(second.legacy_acp_disabled, 1, "rows remain visible");
    }

    #[test]
    fn fresh_workspace_is_undecided_with_no_grants_and_guidance() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path());
        let base = temp.path().join("state");

        let overview = collect_default(&base, &root, &EditorSettings::default());

        assert!(!overview.trusted);
        assert!(overview.explicit_profiles.is_empty());
        assert!(overview.auto_profiles.is_empty());
        assert!(overview.mcp_grants.is_empty());
        assert!(!overview.mcp_builtin_effective);
        let text = render(&overview);
        assert!(text.contains("workspace: undecided"), "{text}");
        assert!(text.contains("safe-read profiles: none"), "{text}");
        assert!(text.contains("mcp server grants: (none)"), "{text}");
        assert!(text.contains("terminal sandbox backend: sandbox ready (available)"), "{text}");
        assert!(text.contains("trust the workspace first: `ee trust workspace grant`"), "{text}");
        assert!(!text.contains("mcp grant --server ee"), "{text}");
    }

    #[test]
    fn status_names_mode_classification_and_unclassified_fail_closed() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path());
        let base = temp.path().join("state");

        let overview = collect_default(&base, &root, &EditorSettings::default());
        let text = render(&overview);
        assert!(
            text.contains(
                "agent session mode: ask=read-only (builtin), plan=read-only (builtin), \
                 write=writable (builtin)"
            ),
            "{text}"
        );
        assert!(
            text.contains("unknown advertised modes fail closed for trusted writes and terminal"),
            "{text}"
        );
        assert!(text.contains("approval alignment: exact"), "{text}");

        let mut settings = EditorSettings::default();
        settings.agents.read_only_modes.insert(String::from("review"));
        let overview = collect_default(&base, &root, &settings);
        let text = render(&overview);
        assert!(text.contains("review=read-only (config)"), "{text}");
    }

    #[test]
    fn trusted_workspace_reports_profiles_terminal_and_both_grant_kinds() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path());
        let base = temp.path().join("state");

        let decision_store = WorkspaceTrustStore::at(&base, &root).expect("decision store");
        decision_store.set_decision(WorkspaceTrustDecision::Trusted).expect("trusted");
        decision_store.set_terminal_execution(true).expect("terminal");

        let mcp_store = McpTrustStore::at(&base, &root).expect("mcp store");
        mcp_store
            .add_grant(
                McpServerGrant::new(
                    "mcp_server_ee".to_string(),
                    *mcp_store.workspace(),
                    "ee".to_string(),
                    "stdio:ee --mcp-proxy".to_string(),
                    "2026-12-02T00:00:00Z".to_string(),
                    pinned_server_tools(ee_mcp::ToolTransport::Stdio),
                )
                .expect("builtin grant"),
            )
            .expect("grant written");
        mcp_store
            .add_grant(external_grant(*mcp_store.workspace(), "atlas"))
            .expect("external grant written");

        let overview = collect_default(&base, &root, &EditorSettings::default());

        assert_eq!(overview.decision, "trusted");
        assert!(overview.trusted);
        assert!(overview.terminal);
        assert!(overview.explicit_profiles.is_empty());
        assert!(overview.auto_profiles.contains(&"ee_mcp_safe_read".to_string()));
        assert_eq!(overview.mcp_grants.len(), 3);
        assert!(overview.mcp_builtin_effective);
        let text = render(&overview);
        assert!(text.contains("workspace: trusted"), "{text}");
        assert!(text.contains("safe-read profiles: auto (follows workspace trust)"), "{text}");
        assert!(text.contains("terminal: simple execution granted"), "{text}");
        assert!(text.contains("server=ee origin=builtin transport=stdio:ee --mcp-proxy"), "{text}");
        assert!(
            text.contains("server=ee origin=builtin (auto-followed) transport=acp:ee"),
            "{text}"
        );
        assert!(text.contains("server=atlas origin=external"), "{text}");
        assert!(text.contains("mode=pinned"), "{text}");
        assert!(text.contains("(stale: no config entry)"), "{text}");
        assert!(
            text.contains(
                "remove the stale grant for `atlas`: \
`ee agent mcp revoke atlas`"
            ),
            "{text}"
        );
        assert!(!text.contains("ee do trust mcp grant --server ee"), "{text}");
        assert!(!text.contains("ee trust mcp grant"), "{text}");
    }

    #[test]
    fn trusted_workspace_without_stored_grants_reports_auto_followed_builtin() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path());
        let base = temp.path().join("state");

        let decision_store = WorkspaceTrustStore::at(&base, &root).expect("decision store");
        decision_store.set_decision(WorkspaceTrustDecision::Trusted).expect("trusted");

        let overview = collect_default(&base, &root, &EditorSettings::default());

        assert!(overview.trusted);
        assert!(overview.mcp_builtin_effective);
        assert_eq!(overview.mcp_grants.len(), 2);
        assert!(
            overview
                .mcp_grants
                .iter()
                .all(|grant| grant.server == "ee" && grant.origin == "builtin (auto-followed)")
        );
        let text = render(&overview);
        assert!(text.contains("origin=builtin (auto-followed)"), "{text}");
        assert!(!text.contains("mcp server grants: (none)"), "{text}");
        assert!(!text.contains("mcp grant --server ee"), "{text}");
    }

    #[test]
    fn external_grant_with_config_entry_is_not_stale() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path());
        let base = temp.path().join("state");

        let mcp_store = McpTrustStore::at(&base, &root).expect("mcp store");
        mcp_store
            .add_grant(external_grant(*mcp_store.workspace(), "atlas"))
            .expect("grant written");

        let mut settings = EditorSettings::default();
        settings.mcp.servers.insert(
            "atlas".to_string(),
            McpServerSettings::Stdio {
                command: "mcp-server-fake".to_string(),
                args: vec!["--stdio".to_string()],
                env: BTreeMap::new(),
                cwd: None,
            },
        );

        let overview = collect_default(&base, &root, &settings);
        assert_eq!(overview.mcp_grants.len(), 1);
        assert!(!overview.mcp_grants[0].stale, "config entry keeps the grant live");
        let text = render(&overview);
        assert!(!text.contains("stale"), "{text}");
    }

    #[test]
    fn untrusted_workspace_keeps_stored_grants_visible_but_inert() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path());
        let base = temp.path().join("state");

        let decision_store = WorkspaceTrustStore::at(&base, &root).expect("decision store");
        decision_store.set_decision(WorkspaceTrustDecision::Trusted).expect("trusted");
        decision_store.set_terminal_execution(true).expect("terminal");
        let mcp_store = McpTrustStore::at(&base, &root).expect("mcp store");
        mcp_store
            .add_grant(
                McpServerGrant::new(
                    "mcp_server_ee".to_string(),
                    *decision_store.workspace(),
                    "ee".to_string(),
                    "acp:ee".to_string(),
                    "2026-12-02T00:00:00Z".to_string(),
                    pinned_server_tools(ee_mcp::ToolTransport::Acp),
                )
                .expect("builtin grant"),
            )
            .expect("grant written");
        decision_store.set_decision(WorkspaceTrustDecision::Untrusted).expect("untrusted");

        let overview = collect_default(&base, &root, &EditorSettings::default());
        assert_eq!(overview.mcp_grants.len(), 1);
        assert!(!overview.mcp_builtin_effective);
        let text = render(&overview);
        assert!(text.contains("workspace: untrusted"), "{text}");
        assert!(text.contains("server=ee origin=builtin"), "{text}");
        assert!(text.contains("(inert: workspace not trusted)"), "{text}");
        assert!(text.contains("trust the workspace first: `ee trust workspace grant`"), "{text}");
    }

    #[test]
    fn saved_acp_allow_rules_are_reported_with_scope_and_redacted_resource() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path());
        let base = temp.path().join("state");
        let decision_store = WorkspaceTrustStore::at(&base, &root).expect("decision store");
        decision_store.set_decision(WorkspaceTrustDecision::Trusted).expect("trusted");
        let trust = TrustStore::at(&base, &root).expect("trust store");
        trust
            .add_rule(TrustRule::AcpPermission(AcpPermissionRule {
                id: "acp_permission_test".to_string(),
                effect: TrustEffect::Allow,
                scope: TrustRuleScope {
                    workspace: *trust.workspace(),
                    agent: Some("opencode".to_string()),
                    expires_at: None,
                    max_uses: None,
                },
                action: "bash".to_string(),
                resource: "cargo test".to_string(),
                identity_version: ACP_PERMISSION_IDENTITY_VERSION,
                legacy: false,
                pattern: false,
            }))
            .expect("saved ACP rule");

        let overview = collect_at(StatusInputs {
            state_dir: &base,
            workspace_root: &root,
            settings: &EditorSettings::default(),
            sandbox_backend: "sandbox ready",
            sandbox_available: true,
            acp_config_dir: None,
            process_classifier: ClassifierMode::Off,
        })
        .expect("collect");

        assert_eq!(overview.acp_saved.rules.len(), 1);
        assert_eq!(overview.acp_saved.rules[0].action, "bash");
        assert_eq!(overview.acp_saved.rules[0].resource, "<redacted>");
        assert_eq!(overview.acp_saved.scope, "workspace (unified trust document)");
        let text = render(&overview);
        assert!(
            text.contains(
                "acp saved allow-always: 1 of 1 (scope: workspace (unified trust document))"
            ),
            "{text}"
        );
        assert!(!text.contains("cargo test"), "{text}");
    }

    #[test]
    fn classifier_is_resolved_per_agent_server_environment() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path());
        let base = temp.path().join("state");

        let mut settings = EditorSettings::default();
        settings
            .agents
            .servers
            .insert("opencode".to_string(), agent_server(&[("EE_APPROVAL_CLASSIFIER", "auto")]));
        settings
            .agents
            .servers
            .insert("openrouter".to_string(), agent_server(&[("EE_APPROVAL_CLASSIFIER", "off")]));
        settings.agents.servers.insert(
            "secret".to_string(),
            agent_server(&[("EE_APPROVAL_CLASSIFIER", "secret://classifier")]),
        );

        let overview = collect_default(&base, &root, &settings);
        let opencode = overview
            .classifiers
            .iter()
            .find(|classifier| classifier.agent == "opencode")
            .expect("opencode classifier");
        assert_eq!(opencode.mode, "auto");
        assert_eq!(opencode.source, "server env");
        let openrouter = overview
            .classifiers
            .iter()
            .find(|classifier| classifier.agent == "openrouter")
            .expect("openrouter classifier");
        assert_eq!(openrouter.mode, "off");
        let secret = overview
            .classifiers
            .iter()
            .find(|classifier| classifier.agent == "secret")
            .expect("secret classifier");
        assert_eq!(secret.mode, "unknown");
        assert!(secret.source.contains("secret reference"));

        let text = render(&overview);
        assert!(text.contains("agent=opencode auto (server env)"), "{text}");
        assert!(text.contains("agent=openrouter off (server env)"), "{text}");

        let mut process_only = EditorSettings::default();
        process_only.agents.servers.clear();
        let overview = collect_at(StatusInputs {
            state_dir: &base,
            workspace_root: &root,
            settings: &process_only,
            sandbox_backend: "sandbox ready",
            sandbox_available: true,
            acp_config_dir: None,
            process_classifier: ClassifierMode::Auto,
        })
        .expect("collect");
        assert_eq!(overview.classifiers.len(), 1);
        assert_eq!(overview.classifiers[0].mode, "auto");
        assert_eq!(overview.classifiers[0].source, "process env");
        let text = render(&overview);
        assert!(text.contains("agent=(no agents configured) auto (process env)"), "{text}");
    }

    #[test]
    fn configured_acp_rules_are_reported_and_invalid_shapes_fail_visible() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path());
        let base = temp.path().join("state");

        let mut settings = EditorSettings::default();
        settings.agents.permissions = Some(serde_json::json!({"bash": {"cargo test": "deny"}}));
        let overview = collect_default(&base, &root, &settings);
        assert!(overview.acp_configured.error.is_none());
        assert_eq!(overview.acp_configured.rules.len(), 1);
        assert_eq!(overview.acp_configured.rules[0].effect, "deny");
        assert_eq!(overview.acp_configured.rules[0].resource, "<redacted>");

        settings.agents.permissions = Some(serde_json::json!({"bash": 42}));
        let overview = collect_default(&base, &root, &settings);
        assert!(overview.acp_configured.rules.is_empty());
        assert!(overview.acp_configured.error.is_some());
        let text = render(&overview);
        assert!(text.contains("invalid [agents.permissions]"), "{text}");
    }
}
