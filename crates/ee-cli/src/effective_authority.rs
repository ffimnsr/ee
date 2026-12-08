//! One bounded effective-authority report shared by `ee trust` and the
//! in-editor `/permissions` summary.
//!
//! The report is read-only: it never resolves secret references, writes a
//! permit, or evaluates a request. It answers the same question on both
//! surfaces: what is effective, where does it come from, and which command
//! revokes it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Serialize;

pub(crate) use crate::config::ClassifierMode;
use crate::config::{AgentsSettings, McpServerSettings};
use crate::policy::{McpServerGrant, TrustRule, WorkspaceIdentity};
use crate::workspace_trust::WorkspaceTrustDecision;

/// Environment variable that arms the approval classifier inside an agent
/// server environment.
pub(crate) const APPROVAL_CLASSIFIER_ENV: &str = "EE_APPROVAL_CLASSIFIER";

/// Environment variable that selects the classifier model slot.
pub(crate) const APPROVAL_CLASSIFIER_MODEL_ENV: &str = "EE_APPROVAL_CLASSIFIER_MODEL";

/// Reads the process-level classifier setting once for callers that need the
/// fallback. Secret values are never read.
pub(crate) fn process_classifier() -> ClassifierMode {
    std::env::var(APPROVAL_CLASSIFIER_ENV)
        .map(|value| ClassifierMode::parse_or_off(&value))
        .unwrap_or(ClassifierMode::Off)
}

/// One configured agent's effective classifier state.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ClassifierAuthority {
    pub(crate) agent: String,
    pub(crate) mode: &'static str,
    pub(crate) source: &'static str,
}

/// One ACP permission rule row. `resource` is redacted unless it is a
/// wildcard or side-effect class, so status never prints command arguments,
/// paths, or URLs.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct AcpRuleAuthority {
    pub(crate) action: String,
    pub(crate) effect: &'static str,
    pub(crate) resource: String,
    pub(crate) agent: Option<String>,
}

/// One ACP permission ruleset, configured or saved.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct AcpRuleSetAuthority {
    pub(crate) scope: &'static str,
    /// Total rows on disk, before the display cap.
    pub(crate) total: usize,
    pub(crate) rules: Vec<AcpRuleAuthority>,
    pub(crate) error: Option<String>,
}

/// One MCP grant line, including auto-followed builtin manifests.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct McpAuthorityGrant {
    pub(crate) server: String,
    pub(crate) origin: &'static str,
    pub(crate) transport: String,
    pub(crate) mode: &'static str,
    pub(crate) tools: usize,
    pub(crate) execute: bool,
    /// Builtin terminal-execution yolo flag; independent of external `mode`.
    pub(crate) terminal_unrestricted: bool,
    pub(crate) stale: bool,
    pub(crate) effective: bool,
}

/// Inputs for one report. The caller loads the stores; the collector merges
/// auto-follow authority and normalizes display values.
pub(crate) struct AuthorityInputs<'a> {
    pub(crate) workspace: String,
    pub(crate) identity: WorkspaceIdentity,
    pub(crate) decision: Option<WorkspaceTrustDecision>,
    /// `[s]ession` trust scoped to this exact workspace identity.
    pub(crate) session_trusted: bool,
    pub(crate) terminal: bool,
    pub(crate) terminal_unrestricted: bool,
    /// Effective (enabled, unexpired) workspace rules.
    pub(crate) effective_rules: &'a [TrustRule],
    /// Stored MCP grants, before auto-follow merge.
    pub(crate) stored_mcp_grants: &'a [McpServerGrant],
    pub(crate) settings: &'a AgentsSettings,
    pub(crate) mcp_servers: &'a BTreeMap<String, McpServerSettings>,
    /// Disabled legacy ACP rows seen in the managed document, shown so the
    /// one-time import is never silent.
    pub(crate) legacy_acp_disabled: usize,
    pub(crate) sandbox_backend: String,
    pub(crate) sandbox_available: bool,
    /// Session-local `/approval` values. CLI reports leave this empty; the
    /// pane marks them `session-only, not persisted`.
    pub(crate) session_approvals: Vec<String>,
    /// Advertised mode id per live session. CLI reports leave this empty.
    pub(crate) active_modes: Vec<(String, String)>,
    pub(crate) process_classifier: ClassifierMode,
    pub(crate) store_path: PathBuf,
    /// Repository-layer inputs that require workspace trust.
    pub(crate) workspace_secret_refs: usize,
    pub(crate) workspace_plugins: usize,
    pub(crate) workspace_grammar_overrides: usize,
    pub(crate) additional_workspace_dirs: usize,
}

/// One configured or built-in agent mode and its read-only contract.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ModeAuthorityRow {
    pub(crate) mode: String,
    pub(crate) class: &'static str,
    pub(crate) source: &'static str,
}

/// One live session's advertised mode and classification.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ActiveModeAuthority {
    pub(crate) session: String,
    pub(crate) mode: String,
    pub(crate) class: &'static str,
    pub(crate) source: &'static str,
}

/// Canonical agent-session-mode vocabulary used by every trusted path.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ModeAuthority {
    /// `agents.read_only_modes` is explicitly empty: every mode is writable.
    pub(crate) empty_override: bool,
    pub(crate) rows: Vec<ModeAuthorityRow>,
    pub(crate) active: Vec<ActiveModeAuthority>,
}

/// The bounded report consumed by both status surfaces.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct EffectiveAuthority {
    pub(crate) workspace: String,
    pub(crate) decision: &'static str,
    pub(crate) trusted: bool,
    /// `[s]ession` trust scoped to the current workspace identity.
    pub(crate) session_trusted: bool,
    pub(crate) terminal: bool,
    pub(crate) terminal_unrestricted: bool,
    /// Effective safe-read bundles that follow the trusted decision.
    pub(crate) auto_profiles: Vec<String>,
    /// Legacy explicit profile rules still stored on the document.
    pub(crate) explicit_profiles: Vec<String>,
    pub(crate) mcp_grants: Vec<McpAuthorityGrant>,
    /// Total MCP grants before the display cap.
    pub(crate) mcp_total: usize,
    pub(crate) mcp_builtin_effective: bool,
    pub(crate) acp_configured: AcpRuleSetAuthority,
    pub(crate) acp_saved: AcpRuleSetAuthority,
    pub(crate) legacy_acp_disabled: usize,
    pub(crate) alignment: String,
    pub(crate) classifiers: Vec<ClassifierAuthority>,
    pub(crate) mode_authority: ModeAuthority,
    pub(crate) remote_permission_mode: String,
    pub(crate) terminal_sandbox: String,
    pub(crate) process_sandbox: String,
    pub(crate) sandbox_backend: String,
    pub(crate) sandbox_available: bool,
    pub(crate) session_approvals: Vec<String>,
    pub(crate) store_path: PathBuf,
    /// Repository-layer inputs that require workspace trust.
    pub(crate) workspace_secret_refs: usize,
    pub(crate) workspace_plugins: usize,
    pub(crate) workspace_grammar_overrides: usize,
    pub(crate) additional_workspace_dirs: usize,
}

/// Maximum rows any status surface prints.
pub(crate) const MAX_AUTHORITY_ROWS: usize = 64;

/// Builds the report without side effects.
pub(crate) fn collect(inputs: AuthorityInputs<'_>) -> EffectiveAuthority {
    let trusted =
        inputs.decision == Some(WorkspaceTrustDecision::Trusted) || inputs.session_trusted;
    let decision = match inputs.decision {
        Some(WorkspaceTrustDecision::Trusted) => "trusted",
        Some(WorkspaceTrustDecision::Untrusted) => "untrusted",
        None => "undecided",
    };

    let mut explicit_profiles = Vec::new();
    for rule in inputs.effective_rules {
        let profile = match rule {
            TrustRule::McpReadProfile(rule) => Some(rule.profile.as_str()),
            TrustRule::Profile(rule) => Some(rule.profile.as_str()),
            _ => None,
        };
        if let Some(profile) = profile
            && !explicit_profiles.iter().any(|existing| existing == profile)
        {
            explicit_profiles.push(profile.to_string());
        }
    }

    let auto_profiles = if trusted {
        let mut profiles = Vec::new();
        for rule in crate::policy::auto_follow_rules(inputs.identity) {
            let profile = match rule {
                TrustRule::McpReadProfile(rule) => rule.profile,
                TrustRule::Profile(rule) => rule.profile,
                _ => continue,
            };
            if !profiles.iter().any(|existing| existing == &profile) {
                profiles.push(profile);
            }
        }
        profiles
    } else {
        Vec::new()
    };

    let merged = if trusted {
        crate::policy::merge_builtin_auto_follow(
            &crate::policy::McpServerTrust::new(inputs.stored_mcp_grants.to_vec()),
            inputs.identity,
        )
    } else {
        crate::policy::McpServerTrust::new(inputs.stored_mcp_grants.to_vec())
    };
    let mcp_total = merged.grants().len();
    let mcp_grants = merged
        .grants()
        .iter()
        .take(MAX_AUTHORITY_ROWS)
        .map(|grant| McpAuthorityGrant {
            server: grant.server.clone(),
            origin: if grant.id.starts_with("auto_follow_ee_") {
                "builtin (auto-followed)"
            } else {
                grant.origin.as_str()
            },
            transport: grant.transport_identity.clone(),
            mode: grant.trust_mode.as_str(),
            tools: grant.tool_count(),
            execute: grant.includes_execution(),
            terminal_unrestricted: grant.includes_unrestricted_execution(),
            stale: grant.origin.as_str() == "external"
                && !inputs.mcp_servers.contains_key(&grant.server),
            effective: trusted,
        })
        .collect::<Vec<_>>();
    let mcp_builtin_effective =
        trusted && mcp_grants.iter().any(|grant| grant.server == "ee" && grant.effective);

    EffectiveAuthority {
        workspace: inputs.workspace,
        decision,
        trusted,
        session_trusted: inputs.session_trusted,
        terminal: inputs.terminal,
        terminal_unrestricted: inputs.terminal_unrestricted,
        auto_profiles,
        explicit_profiles,
        mcp_grants,
        mcp_total,
        mcp_builtin_effective,
        acp_configured: configured_acp(inputs.settings),
        acp_saved: saved_acp(inputs.effective_rules),
        legacy_acp_disabled: inputs.legacy_acp_disabled,
        alignment: inputs.settings.approval.alignment.label().to_string(),
        classifiers: classifier_authority(
            &inputs.settings.servers,
            inputs.process_classifier,
            &inputs.settings.approval,
        ),
        mode_authority: mode_authority(inputs.settings, inputs.active_modes),
        remote_permission_mode: inputs
            .settings
            .remote_permission_mode
            .clone()
            .unwrap_or_else(|| "ask (default)".to_string()),
        terminal_sandbox: format!(
            "mode={} read={} network={} on_unavailable={} write_paths={}",
            inputs.settings.sandbox.terminal.mode.label(),
            inputs.settings.sandbox.terminal.read.label(),
            inputs.settings.sandbox.terminal.network.label(),
            inputs.settings.sandbox.terminal.on_unavailable.label(),
            inputs.settings.sandbox.terminal.write_paths.len()
        ),
        process_sandbox: format!(
            "mode={} read={} network={} on_unavailable={} write_paths={}",
            inputs.settings.sandbox.agent_process.mode.label(),
            inputs.settings.sandbox.agent_process.read.label(),
            inputs.settings.sandbox.agent_process.network.label(),
            inputs.settings.sandbox.agent_process.on_unavailable.label(),
            inputs.settings.sandbox.agent_process.write_paths.len()
        ),
        sandbox_backend: inputs.sandbox_backend,
        sandbox_available: inputs.sandbox_available,
        session_approvals: inputs.session_approvals,
        store_path: inputs.store_path,
        workspace_secret_refs: inputs.workspace_secret_refs,
        workspace_plugins: inputs.workspace_plugins,
        workspace_grammar_overrides: inputs.workspace_grammar_overrides,
        additional_workspace_dirs: inputs.additional_workspace_dirs,
    }
}

fn configured_acp(settings: &AgentsSettings) -> AcpRuleSetAuthority {
    let Some(value) = settings.permissions.as_ref() else {
        return AcpRuleSetAuthority {
            scope: "merged config (repo layers deny-only)",
            total: 0,
            rules: Vec::new(),
            error: None,
        };
    };
    match ee_agent_host::PermissionRuleset::from_value(value) {
        Ok(ruleset) => AcpRuleSetAuthority {
            scope: "merged config (repo layers deny-only)",
            total: ruleset.rules().len(),
            rules: ruleset.rules().iter().take(MAX_AUTHORITY_ROWS).map(acp_rule).collect(),
            error: None,
        },
        Err(error) => AcpRuleSetAuthority {
            scope: "merged config (repo layers deny-only)",
            total: 0,
            rules: Vec::new(),
            error: Some(format!("invalid [agents.permissions]: {error}")),
        },
    }
}

fn saved_acp(rules: &[TrustRule]) -> AcpRuleSetAuthority {
    const SCOPE: &str = "workspace (unified trust document)";
    let saved = rules
        .iter()
        .filter_map(|rule| match rule.untemplated() {
            TrustRule::AcpPermission(rule) => Some(acp_rule_from_saved(rule)),
            _ => None,
        })
        .collect::<Vec<_>>();
    AcpRuleSetAuthority { scope: SCOPE, total: saved.len(), rules: saved, error: None }
}

fn acp_rule_from_saved(rule: &crate::policy::AcpPermissionRule) -> AcpRuleAuthority {
    AcpRuleAuthority {
        action: bounded(&rule.action, 120),
        effect: trust_effect_label(rule.effect),
        resource: redacted_resource(&rule.resource),
        agent: rule.scope.agent.clone(),
    }
}

fn trust_effect_label(effect: crate::policy::TrustEffect) -> &'static str {
    match effect {
        crate::policy::TrustEffect::Allow => "allow",
        crate::policy::TrustEffect::Deny => "deny",
        crate::policy::TrustEffect::Confirm => "ask",
    }
}

fn acp_rule(rule: &ee_agent_host::PermissionRule) -> AcpRuleAuthority {
    AcpRuleAuthority {
        action: bounded(&rule.action, 120),
        effect: rule.effect.as_str(),
        resource: redacted_resource(&rule.resource),
        agent: rule.agent.clone(),
    }
}

fn redacted_resource(resource: &str) -> String {
    if resource == "*" || resource.starts_with("class:") {
        bounded(resource, 120)
    } else {
        "<redacted>".to_string()
    }
}

fn classifier_authority(
    servers: &BTreeMap<String, crate::config::AgentServerSettings>,
    process: ClassifierMode,
    approval: &crate::config::AgentApprovalSettings,
) -> Vec<ClassifierAuthority> {
    if servers.is_empty() {
        return vec![ClassifierAuthority {
            agent: "(no agents configured)".to_string(),
            mode: process.label(),
            source: "process env",
        }];
    }
    servers
        .iter()
        .map(|(id, server)| {
            let Some(value) = server.env.get(APPROVAL_CLASSIFIER_ENV) else {
                return ClassifierAuthority {
                    agent: id.clone(),
                    mode: process.label(),
                    source: "process env",
                };
            };
            if let Some(mode) = approval.classifier {
                return ClassifierAuthority {
                    agent: id.clone(),
                    mode: mode.label(),
                    source: "typed agents.approval",
                };
            }
            if crate::secrets::is_secret_reference_text(&value.raw) {
                return ClassifierAuthority {
                    agent: id.clone(),
                    mode: "unknown",
                    source: "server env (secret reference; not inspected)",
                };
            }
            ClassifierAuthority {
                agent: id.clone(),
                mode: ClassifierMode::parse_or_off(&value.raw).label(),
                source: "server env",
            }
        })
        .collect()
}

fn mode_authority(settings: &AgentsSettings, active_modes: Vec<(String, String)>) -> ModeAuthority {
    let classify =
        |mode: &str| crate::mode_vocabulary::classify(Some(mode), &settings.read_only_modes);
    let mut rows = Vec::new();
    for mode in crate::mode_vocabulary::BUILTIN_MODE_IDS {
        let classification = classify(mode);
        rows.push(ModeAuthorityRow {
            mode: mode.to_string(),
            class: classification.class.label(),
            source: classification.source.label(),
        });
    }
    let mut custom = settings
        .read_only_modes
        .iter()
        .filter(|mode| {
            !crate::mode_vocabulary::BUILTIN_MODE_IDS
                .iter()
                .any(|builtin| builtin.eq_ignore_ascii_case(mode))
        })
        .cloned()
        .collect::<Vec<_>>();
    custom.sort();
    for mode in custom {
        let classification = classify(&mode);
        rows.push(ModeAuthorityRow {
            mode: bounded(&mode, 80),
            class: classification.class.label(),
            source: classification.source.label(),
        });
    }
    let active = active_modes
        .into_iter()
        .take(MAX_AUTHORITY_ROWS)
        .map(|(session, mode)| {
            let classification = classify(&mode);
            ActiveModeAuthority {
                session: bounded(&session, 80),
                mode: bounded(&mode, 80),
                class: classification.class.label(),
                source: classification.source.label(),
            }
        })
        .collect();
    ModeAuthority { empty_override: settings.read_only_modes.is_empty(), rows, active }
}

fn bounded(value: &str, max_chars: usize) -> String {
    let mut output = value.chars().take(max_chars).collect::<String>();
    if value.chars().count() > max_chars {
        output.push_str("...");
    }
    output
}

/// Renders repository-layer inputs whose effectiveness depends on workspace
/// trust, shared by `ee trust` and `/permissions`.
pub(crate) fn render_workspace_layers(text: &mut String, authority: &EffectiveAuthority) {
    use std::fmt::Write as _;

    let _ = writeln!(
        text,
        "workspace layers: secret-refs={} plugins={} grammar-overrides={} add-dirs={} ({}; session-trust={})",
        authority.workspace_secret_refs,
        authority.workspace_plugins,
        authority.workspace_grammar_overrides,
        authority.additional_workspace_dirs,
        if authority.trusted {
            "active on the trusted workspace"
        } else {
            "inert until workspace trust is granted"
        },
        authority.session_trusted
    );
}

/// Renders the shared ACP permission lines used by both status surfaces.
pub(crate) fn render_acp_authority(text: &mut String, authority: &EffectiveAuthority) {
    use std::fmt::Write as _;

    let _ = writeln!(
        text,
        "acp configured rules: {} of {} (scope: {})",
        authority.acp_configured.rules.len(),
        authority.acp_configured.total,
        authority.acp_configured.scope
    );
    if let Some(error) = &authority.acp_configured.error {
        let _ = writeln!(text, "  error: {error}");
    }
    for rule in &authority.acp_configured.rules {
        let _ = writeln!(
            text,
            "  {} {} resource={} agent={}",
            rule.effect,
            rule.action,
            rule.resource,
            rule.agent.as_deref().unwrap_or("all")
        );
    }
    let _ = writeln!(
        text,
        "acp saved allow-always: {} of {} (scope: {})",
        authority.acp_saved.rules.len(),
        authority.acp_saved.total,
        authority.acp_saved.scope
    );
    if let Some(error) = &authority.acp_saved.error {
        let _ = writeln!(text, "  error: {error}");
    }
    for rule in &authority.acp_saved.rules {
        let _ = writeln!(
            text,
            "  {} {} resource={} agent={}",
            rule.effect,
            rule.action,
            rule.resource,
            rule.agent.as_deref().unwrap_or("all")
        );
    }
    if authority.legacy_acp_disabled > 0 {
        let _ = writeln!(
            text,
            "acp legacy import: {} disabled row(s); re-approve in this workspace",
            authority.legacy_acp_disabled
        );
    }
}

/// Renders classifier lines shared by both status surfaces.
pub(crate) fn render_classifier_authority(text: &mut String, authority: &EffectiveAuthority) {
    use std::fmt::Write as _;

    for classifier in &authority.classifiers {
        let _ = writeln!(
            text,
            "approval classifier: agent={} {} ({})",
            classifier.agent, classifier.mode, classifier.source
        );
    }
}

/// Renders the canonical agent-session-mode classification used by both
/// status surfaces.
pub(crate) fn render_mode_authority(text: &mut String, authority: &EffectiveAuthority) {
    use std::fmt::Write as _;

    let rows = authority
        .mode_authority
        .rows
        .iter()
        .map(|row| format!("{}={} ({})", row.mode, row.class, row.source))
        .collect::<Vec<_>>()
        .join(", ");
    let _ = writeln!(text, "agent session mode: {rows}");
    let override_line = if authority.mode_authority.empty_override {
        "agents.read_only_modes is empty; every advertised mode permits trusted writes and terminal \
         (explicit opt-out)"
    } else {
        "unknown advertised modes fail closed for trusted writes and terminal; list read-only ids \
         in [agents] read_only_modes"
    };
    let _ = writeln!(text, "agent session mode override: {override_line}");
    for active in &authority.mode_authority.active {
        let _ = writeln!(
            text,
            "active agent mode: session={} {}={} ({})",
            active.session, active.mode, active.class, active.source
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_paths_commands_and_urls_but_keeps_wildcards() {
        assert_eq!(redacted_resource("*"), "*");
        assert_eq!(redacted_resource("class:write"), "class:write");
        assert_eq!(redacted_resource("/tmp/secret.txt"), "<redacted>");
        assert_eq!(redacted_resource("cargo test"), "<redacted>");
        assert_eq!(redacted_resource("https://example.com/x"), "<redacted>");
    }

    #[test]
    fn classifier_parse_is_fail_closed() {
        assert_eq!(ClassifierMode::parse_or_off("auto"), ClassifierMode::Auto);
        assert_eq!(ClassifierMode::parse_or_off(" AUTO "), ClassifierMode::Auto);
        assert_eq!(ClassifierMode::parse_or_off("on"), ClassifierMode::Off);
        assert_eq!(ClassifierMode::parse_or_off(""), ClassifierMode::Off);
    }

    #[test]
    fn workspace_layers_are_reported_and_marked_inert_until_trusted() {
        let settings = crate::config::AgentsSettings::default();
        let servers = std::collections::BTreeMap::new();
        let identity = WorkspaceIdentity::from_canonical_root_bytes(b"/work/repo");
        let authority = collect(AuthorityInputs {
            workspace: String::from("/work/repo"),
            identity,
            decision: None,
            session_trusted: false,
            terminal: false,
            terminal_unrestricted: false,
            effective_rules: &[],
            stored_mcp_grants: &[],
            settings: &settings,
            mcp_servers: &servers,
            legacy_acp_disabled: 0,
            sandbox_backend: String::from("test"),
            sandbox_available: true,
            session_approvals: Vec::new(),
            active_modes: Vec::new(),
            process_classifier: ClassifierMode::Off,
            store_path: std::path::PathBuf::from("/state/trust/repo.toml"),
            workspace_secret_refs: 2,
            workspace_plugins: 1,
            workspace_grammar_overrides: 3,
            additional_workspace_dirs: 1,
        });
        let mut text = String::new();
        render_workspace_layers(&mut text, &authority);
        assert!(text.contains("secret-refs=2"), "{text}");
        assert!(text.contains("plugins=1"), "{text}");
        assert!(text.contains("grammar-overrides=3"), "{text}");
        assert!(text.contains("add-dirs=1"), "{text}");
        assert!(text.contains("inert until workspace trust is granted"), "{text}");
    }

    #[test]
    fn session_trust_counts_as_trusted_authority() {
        let settings = crate::config::AgentsSettings::default();
        let servers = std::collections::BTreeMap::new();
        let identity = WorkspaceIdentity::from_canonical_root_bytes(b"/work/repo");
        let authority = collect(AuthorityInputs {
            workspace: String::from("/work/repo"),
            identity,
            decision: None,
            session_trusted: true,
            terminal: false,
            terminal_unrestricted: false,
            effective_rules: &[],
            stored_mcp_grants: &[],
            settings: &settings,
            mcp_servers: &servers,
            legacy_acp_disabled: 0,
            sandbox_backend: String::from("test"),
            sandbox_available: true,
            session_approvals: Vec::new(),
            active_modes: Vec::new(),
            process_classifier: ClassifierMode::Off,
            store_path: std::path::PathBuf::from("/state/trust/repo.toml"),
            workspace_secret_refs: 1,
            workspace_plugins: 0,
            workspace_grammar_overrides: 0,
            additional_workspace_dirs: 0,
        });
        assert!(authority.trusted, "a session-only grant is live authority");
        let mut text = String::new();
        render_workspace_layers(&mut text, &authority);
        assert!(text.contains("active on the trusted workspace"), "{text}");
        assert!(text.contains("session-trust=true"), "{text}");
    }
}
