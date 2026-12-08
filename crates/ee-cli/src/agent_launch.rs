//! Shared agent launch resolution for the editor and headless serve paths.
//!
//! Exactly one place turns merged `[agents.servers]` settings into
//! `AgentProcessConfig` values, resolving `secret://` references through the
//! same store and workspace trust policy in both frontends.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use ee_agent_host::AgentProcessConfig;
use ee_sandbox::{SandboxPolicy, SandboxSpec};

use crate::config::{AgentApprovalSettings, AgentProcessSandboxSettings, AgentServerSettings};
use crate::secrets::SecretStore;
use crate::secrets::resolve::{WorkspaceRefPolicy, agent_env_has_references, resolve_agent_env};

/// Resolved launch inputs for every configured agent.
#[derive(Debug, Default)]
pub(crate) struct ResolvedAgentLaunches {
    /// Agent id → process config.
    pub(crate) agents: BTreeMap<String, AgentProcessConfig>,
    /// Secret-like final env values for diagnostics redaction.
    pub(crate) secret_values: Vec<String>,
    /// Agent id → bounded launch failure message.
    pub(crate) failures: BTreeMap<String, String>,
}

/// Workspace-scoped sandbox template for agent subprocesses.
#[derive(Debug, Clone)]
pub(crate) struct AgentSandboxTemplate {
    workspace: PathBuf,
    policy: SandboxPolicy,
}

/// Resolved agent-process containment for launch resolution.
#[derive(Debug, Clone)]
pub(crate) enum AgentSandboxResolution {
    /// `[agents.sandbox.agent_process].mode = "off"`.
    Disabled,
    /// Sandbox every configured agent process.
    Enabled(AgentSandboxTemplate),
    /// The configured sandbox cannot be built or run: fail every launch.
    Failed(String),
}

impl AgentSandboxResolution {
    /// Resolves the host-global agent-process policy. A sandbox that is
    /// configured but unavailable never silently runs agents unsandboxed:
    /// `deny` and `prompt` (no launch-time prompt exists) fail closed, and
    /// `warn` degrades explicitly with a warning.
    pub(crate) fn from_settings(
        workspace: Option<&std::path::Path>,
        settings: &AgentProcessSandboxSettings,
    ) -> Self {
        if settings.mode == crate::config::AgentProcessSandboxMode::Off {
            return Self::Disabled;
        }
        let Some(workspace) = workspace else {
            return Self::Failed(String::from(
                "agents.sandbox.agent_process requires a primary workspace root",
            ));
        };
        let workspace = match std::fs::canonicalize(workspace) {
            Ok(workspace) => workspace,
            Err(error) => {
                return Self::Failed(format!(
                    "agents.sandbox.agent_process workspace {} cannot be resolved: {error}",
                    workspace.display()
                ));
            }
        };
        let probe = ee_sandbox::cached_probe();
        if !probe.available {
            let message = format!(
                "agents.sandbox.agent_process is enabled but unavailable: {}",
                probe.summary()
            );
            if settings.on_unavailable == crate::config::SandboxUnavailable::Warn {
                eprintln!("ee: warning: {message}; starting agents without containment");
                return Self::Disabled;
            }
            return Self::Failed(format!(
                "{message} (set on_unavailable = \"warn\" to run explicitly without containment)"
            ));
        }
        let policy = agent_process_sandbox_policy(settings);
        if let Err(error) = policy.spec_for(&workspace, &workspace) {
            return Self::Failed(format!(
                "agents.sandbox.agent_process policy cannot be applied: {error}"
            ));
        }
        Self::Enabled(AgentSandboxTemplate { workspace, policy })
    }

    /// Builds a process sandbox for one agent cwd, or reports why it cannot.
    fn spec_for(&self, cwd: Option<&std::path::Path>) -> Result<Option<SandboxSpec>, String> {
        match self {
            Self::Disabled => Ok(None),
            Self::Failed(message) => Err(message.clone()),
            Self::Enabled(template) => {
                let cwd = cwd.unwrap_or(&template.workspace);
                template.policy.spec_for(&template.workspace, cwd).map(Some).map_err(|error| {
                    format!("agents.sandbox.agent_process cannot contain this agent cwd: {error}")
                })
            }
        }
    }

    /// Template for host-spawned MCP servers. `None` only when the resolved
    /// policy explicitly runs uncontained; a failed resolution returns a
    /// fail-closed template so no caller silently spawns unsandboxed.
    pub(crate) fn mcp_process_sandbox(&self) -> Option<ee_agent_host::McpProcessSandbox> {
        match self {
            Self::Enabled(template) => Some(ee_agent_host::McpProcessSandbox::new(
                template.workspace.clone(),
                template.policy.clone(),
            )),
            Self::Disabled => None,
            Self::Failed(message) => {
                Some(ee_agent_host::McpProcessSandbox::failed(message.clone()))
            }
        }
    }
}

/// Shared agent-process policy plus the host state/cache directories that
/// agent sessions, harness runs, and helper processes need to write.
///
/// The state root (`$XDG_STATE_HOME/ee`) is deliberately never granted: it
/// contains the host-local trust documents (`trust/`) and the remote audit
/// log, which a sandboxed agent must not be able to mutate. Only explicit
/// subdirectories that never contain trust or audit state are granted.
pub(crate) fn agent_process_sandbox_policy(
    settings: &AgentProcessSandboxSettings,
) -> SandboxPolicy {
    let mut policy = settings.policy();
    for path in [
        dirs::data_local_dir().map(|dir| dir.join("ee").join("agent-sessions")),
        dirs::state_dir().map(|dir| dir.join("ee").join("config-warnings")),
        dirs::cache_dir().map(|dir| dir.join("ee")),
    ]
    .into_iter()
    .flatten()
    {
        if path.is_dir() && !policy.write_paths.iter().any(|existing| existing == &path) {
            policy.write_paths.push(path);
        }
    }
    policy
}

/// Applies the resolved agent-process containment policy to stdio MCP
/// servers. A server whose cwd/policy cannot be contained is removed when the
/// policy fails closed (`deny`/`prompt`); `on_unavailable = "warn"` keeps it
/// with an explicit warning.
pub(crate) fn apply_mcp_process_sandbox(
    configs: &mut BTreeMap<String, ee_mcp::McpServerConfig>,
    settings: &AgentProcessSandboxSettings,
    workspace: Option<&std::path::Path>,
) {
    if settings.mode == crate::config::AgentProcessSandboxMode::Off {
        return;
    }
    if !ee_sandbox::cached_probe().available
        && settings.on_unavailable == crate::config::SandboxUnavailable::Warn
    {
        eprintln!(
            "ee: warning: agents.sandbox.agent_process backend is unavailable; stdio MCP servers run unsandboxed"
        );
        return;
    }
    // `deny`/`prompt` keep the spec so the spawn fails closed with the backend
    // detail instead of silently dropping containment.
    let Some(workspace) = workspace else {
        eprintln!(
            "ee: warning: agents.sandbox.agent_process requires a workspace root; disabling stdio MCP servers"
        );
        configs.retain(|_, config| !matches!(config.kind, ee_mcp::McpServerKind::Stdio(_)));
        return;
    };
    let policy = agent_process_sandbox_policy(settings);
    let mut rejected = Vec::new();
    for (id, config) in configs.iter_mut() {
        let ee_mcp::McpServerKind::Stdio(stdio) = &mut config.kind else {
            continue;
        };
        let cwd = stdio.cwd.clone().unwrap_or_else(|| workspace.to_path_buf());
        match policy.spec_for(workspace, &cwd) {
            Ok(spec) => stdio.sandbox = Some(std::sync::Arc::new(spec)),
            Err(error) => {
                let message = format!(
                    "mcp server `{id}` cannot be contained by agents.sandbox.agent_process: {error}"
                );
                if settings.on_unavailable == crate::config::SandboxUnavailable::Warn {
                    eprintln!("ee: warning: {message}; running it unsandboxed");
                } else {
                    eprintln!("ee: warning: {message}; server disabled");
                    rejected.push(id.clone());
                }
            }
        }
    }
    for id in rejected {
        configs.remove(&id);
    }
}

/// Resolves every configured agent server into a launch config.
///
/// A server whose secret references cannot resolve is skipped and reported;
/// it is never spawned with partial credentials.
#[must_use]
pub(crate) fn resolve_agent_launches(
    servers: &BTreeMap<String, AgentServerSettings>,
    workspace_servers: &BTreeSet<String>,
    workspace_trusted: bool,
    store: Option<&SecretStore>,
    workspace_policy: WorkspaceRefPolicy,
    sandbox: &AgentSandboxResolution,
) -> ResolvedAgentLaunches {
    let mut resolved = ResolvedAgentLaunches::default();
    for (id, server) in servers {
        if !workspace_trusted && workspace_servers.contains(id) {
            resolved.failures.insert(
                id.clone(),
                String::from("workspace-defined agent server requires `ee trust workspace grant`"),
            );
            continue;
        }
        let sandbox = match sandbox.spec_for(server.cwd.as_deref()) {
            Ok(sandbox) => sandbox,
            Err(error) => {
                resolved.failures.insert(id.clone(), error);
                continue;
            }
        };
        let env = if agent_env_has_references(&server.env) {
            let Some(store) = store else {
                resolved.failures.insert(id.clone(), String::from("secrets store unavailable"));
                continue;
            };
            match resolve_agent_env(store, server, workspace_policy) {
                Ok(env) => env,
                Err(error) => {
                    resolved.failures.insert(id.clone(), error.to_string());
                    continue;
                }
            }
        } else {
            server.env.iter().map(|(key, value)| (key.clone(), value.raw.clone())).collect()
        };
        let mut env = env;
        // `${VAR}` templates expand here, at launch time: user-layer values
        // always expand; workspace-layer templates require a trusted workspace
        // and a missing variable fails this server closed. Resolved secret
        // values are never re-expanded.
        let mut template_error = None;
        for (key, value) in &server.env {
            if crate::secrets::is_secret_reference_text(&value.raw) {
                continue;
            }
            match crate::mcp_resolver::expand_env_templates_tracked(value, workspace_policy) {
                Ok(expanded) => {
                    resolved.secret_values.extend(expanded.secret_values);
                    env.insert(key.clone(), expanded.value);
                }
                Err(error) => {
                    template_error = Some(format!("agents.servers.{id}.env.{key}: {error}"));
                    break;
                }
            }
        }
        if let Some(error) = template_error {
            resolved.failures.insert(id.clone(), error);
            continue;
        }
        // Provider adapters read their configured server id so `/harness` can
        // spawn the CLI with `--agent <id>` instead of the default agent.
        env.insert(
            String::from(ee_agent_protocol::provider_runtime::AGENT_SERVER_ID_ENV),
            id.clone(),
        );
        // Host-owned trust signal. Always strip any configured/inherited value
        // and set it explicitly: without this, an untrusted workspace that
        // inherits `EE_WORKSPACE_TRUSTED=1` from the parent shell would unlock
        // `.env`, middleware, and workspace plugin loads inside the agent.
        env.remove("EE_WORKSPACE_TRUSTED");
        env.insert(
            String::from("EE_WORKSPACE_TRUSTED"),
            if workspace_trusted { String::from("1") } else { String::from("0") },
        );
        for (name, value) in &env {
            if ee_agent_host::redact::is_secret_key(name) {
                resolved.secret_values.push(value.clone());
            }
        }
        resolved.agents.insert(
            id.clone(),
            AgentProcessConfig {
                command: server.command.clone(),
                args: server.args.clone(),
                env,
                cwd: server.cwd.clone(),
                sandbox,
            },
        );
    }
    resolved
}

/// Applies typed `[agents.approval]` classifier settings to resolved launches.
///
/// Only servers that already declare the classifier environment knob (the
/// built-in orchestrator manifests do) are touched; ee never arms a
/// third-party agent it was not explicitly configured for. The typed value
/// overrides the raw config env so one host-global setting drives every
/// capable server.
pub(crate) fn apply_approval_classifier_settings(
    resolved: &mut ResolvedAgentLaunches,
    servers: &BTreeMap<String, AgentServerSettings>,
    approval: &AgentApprovalSettings,
) {
    for (id, process) in &mut resolved.agents {
        let Some(server) = servers.get(id) else {
            continue;
        };
        if !server.env.contains_key(crate::effective_authority::APPROVAL_CLASSIFIER_ENV) {
            continue;
        }
        if let Some(mode) = approval.classifier {
            process.env.insert(
                crate::effective_authority::APPROVAL_CLASSIFIER_ENV.to_string(),
                mode.label().to_string(),
            );
        }
        if let Some(model) = &approval.classifier_model {
            process.env.insert(
                crate::effective_authority::APPROVAL_CLASSIFIER_MODEL_ENV.to_string(),
                model.clone(),
            );
        }
    }
}

/// Applies typed `[agents.servers.<id>]` runtime settings and the host-global
/// worktree policy to resolved launches.
///
/// The typed values reach built-in providers through the canonical
/// `EE_AGENT_*` contract and override any provider-prefixed env left by an
/// older setup. Only explicitly configured values are written, so an unset
/// knob keeps the provider default or its legacy fallback.
pub(crate) fn apply_provider_runtime_settings(
    resolved: &mut ResolvedAgentLaunches,
    servers: &BTreeMap<String, AgentServerSettings>,
    worktree_isolation: Option<bool>,
    keep_worktrees: Option<bool>,
) {
    for (id, process) in &mut resolved.agents {
        if let Some(server) = servers.get(id) {
            server.runtime.apply_to_env(&mut process.env);
        }
        if let Some(enabled) = worktree_isolation {
            process.env.insert(
                String::from(ee_agent_protocol::provider_runtime::WORKTREE_ISOLATION_ENV),
                bool_env(enabled),
            );
        }
        if let Some(keep) = keep_worktrees {
            process.env.insert(
                String::from(ee_agent_protocol::provider_runtime::KEEP_WORKTREES_ENV),
                bool_env(keep),
            );
        }
    }
}

fn bool_env(value: bool) -> String {
    if value { String::from("1") } else { String::from("0") }
}

/// Forwards the single host-owned `[agents.rubber_duck]` policy to every
/// launched provider through the canonical `EE_CRITIC_*` contract.
///
/// Exactly one critic route is active at a time: a cross-provider `agent:<id>`
/// target (or a disabled critic) sets `EE_CRITIC_ENABLED=0` and strips any
/// selected model, so the active provider never registers a second in-process
/// critic. `auto` and `model:<id>` enable the active provider's critic and let
/// it choose the model (`auto`) or honor the exact id.
pub(crate) fn apply_rubber_duck_settings(
    resolved: &mut ResolvedAgentLaunches,
    settings: &crate::config::RubberDuckSettings,
) {
    let (enabled, model) = match (&settings.target, settings.enabled) {
        (crate::config::RubberDuckTarget::Agent(_), _) => (false, None),
        (_, false) => (false, None),
        (crate::config::RubberDuckTarget::Auto, true) => (true, Some(String::from("auto"))),
        (crate::config::RubberDuckTarget::Model(id), true) => (true, Some(id.clone())),
    };
    for process in resolved.agents.values_mut() {
        for legacy in [
            "OPENCODE_CRITIC_MODEL",
            "OPENCODE_RUBBER_DUCK_MODE",
            "OPENROUTER_RUBBER_DUCK_MODEL",
            "OPENROUTER_RUBBER_DUCK_MODEL_FAMILY",
            "OPENROUTER_RUBBER_DUCK_MODE",
            "OPENROUTER_RUBBER_DUCK_MAX_CALLS",
            "OPENROUTER_RUBBER_DUCK_CONTEXT_BYTES",
            "OPENROUTER_RUBBER_DUCK_OUTPUT_BYTES",
            "OPENROUTER_RUBBER_DUCK_TIMEOUT_MS",
        ] {
            process.env.remove(legacy);
        }
        process.env.insert(
            String::from(ee_agent_protocol::provider_runtime::CRITIC_ENABLED_ENV),
            bool_env(enabled),
        );
        match &model {
            Some(model) if enabled => {
                process.env.insert(
                    String::from(ee_agent_protocol::provider_runtime::CRITIC_MODEL_ENV),
                    model.clone(),
                );
            }
            _ => {
                process.env.remove(ee_agent_protocol::provider_runtime::CRITIC_MODEL_ENV);
            }
        }
        match settings.timeout_ms.filter(|_| enabled) {
            Some(timeout_ms) => {
                process.env.insert(
                    String::from(ee_agent_protocol::provider_runtime::CRITIC_TIMEOUT_MS_ENV),
                    timeout_ms.to_string(),
                );
            }
            None => {
                process.env.remove(ee_agent_protocol::provider_runtime::CRITIC_TIMEOUT_MS_ENV);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::config::ConfigLayerKind;
    use crate::config::ConfigSecretValue;

    use super::*;

    fn server(env: BTreeMap<String, ConfigSecretValue>) -> AgentServerSettings {
        AgentServerSettings {
            label: None,
            command: String::from("agent"),
            args: Vec::new(),
            env,
            cwd: None,
            protocol: crate::config::AgentProtocol::V1,
            mcp_servers: None,
            runtime: ee_agent_protocol::RuntimeOverrides::default(),
        }
    }

    #[test]
    fn agent_env_templates_expand_only_when_the_layer_is_allowed() {
        let key = String::from("EE_AGENT_TEMPLATE_TEST");
        let _guard = crate::tests::helpers::EnvVarGuard::set("EE_AGENT_TEMPLATE_TEST", "value");
        let user = BTreeMap::from([(
            key.clone(),
            ConfigSecretValue {
                layer: ConfigLayerKind::UserXdg,
                raw: String::from("${EE_AGENT_TEMPLATE_TEST}"),
            },
        )]);
        let workspace = BTreeMap::from([(
            key.clone(),
            ConfigSecretValue {
                layer: ConfigLayerKind::Ancestor,
                raw: String::from("${EE_AGENT_TEMPLATE_TEST}"),
            },
        )]);

        let servers = BTreeMap::from([(String::from("user"), server(user))]);
        let resolved = resolve_agent_launches(
            &servers,
            &BTreeSet::new(),
            false,
            None,
            WorkspaceRefPolicy::Deny,
            &AgentSandboxResolution::Disabled,
        );
        assert_eq!(
            resolved.agents.get("user").unwrap().env.get(&key),
            Some(&String::from("value")),
            "user-layer templates expand without workspace trust"
        );

        let servers = BTreeMap::from([(String::from("workspace"), server(workspace))]);
        let denied = resolve_agent_launches(
            &servers,
            &BTreeSet::new(),
            false,
            None,
            WorkspaceRefPolicy::Deny,
            &AgentSandboxResolution::Disabled,
        );
        assert!(denied.agents.is_empty());
        assert!(
            denied.failures.get("workspace").is_some_and(|error| error.contains("not trusted")),
            "{:?}",
            denied.failures
        );

        let resolved = resolve_agent_launches(
            &servers,
            &BTreeSet::new(),
            true,
            None,
            WorkspaceRefPolicy::Resolve,
            &AgentSandboxResolution::Disabled,
        );
        assert_eq!(
            resolved.agents.get("workspace").unwrap().env.get(&key),
            Some(&String::from("value"))
        );
    }

    #[test]
    fn typed_runtime_settings_and_worktree_policy_reach_the_child_env() {
        let runtime = ee_agent_protocol::RuntimeOverrides {
            model: Some(String::from("gpt-test")),
            compaction_mode: Some(String::from("auto")),
            retry_max_attempts: Some(2),
            ..Default::default()
        };
        let servers = BTreeMap::from([(
            String::from("provider"),
            AgentServerSettings { runtime, ..server(BTreeMap::new()) },
        )]);
        let mut resolved = resolve_agent_launches(
            &servers,
            &BTreeSet::new(),
            true,
            None,
            WorkspaceRefPolicy::Deny,
            &AgentSandboxResolution::Disabled,
        );
        apply_provider_runtime_settings(&mut resolved, &servers, Some(true), Some(false));

        let env = &resolved.agents.get("provider").expect("resolved launch").env;
        assert_eq!(
            env.get(ee_agent_protocol::provider_runtime::MODEL_ENV),
            Some(&String::from("gpt-test"))
        );
        assert_eq!(
            env.get(ee_agent_protocol::provider_runtime::COMPACTION_MODE_ENV),
            Some(&String::from("auto"))
        );
        assert_eq!(
            env.get(ee_agent_protocol::provider_runtime::RETRY_MAX_ATTEMPTS_ENV),
            Some(&String::from("2"))
        );
        assert_eq!(
            env.get(ee_agent_protocol::provider_runtime::WORKTREE_ISOLATION_ENV),
            Some(&String::from("1"))
        );
        assert_eq!(
            env.get(ee_agent_protocol::provider_runtime::KEEP_WORKTREES_ENV),
            Some(&String::from("0"))
        );
    }

    #[test]
    fn typed_classifier_overrides_declared_server_env_only() {
        let mut declared = BTreeMap::new();
        declared.insert(
            "EE_APPROVAL_CLASSIFIER".to_string(),
            ConfigSecretValue { layer: ConfigLayerKind::UserXdg, raw: String::from("off") },
        );
        let servers = BTreeMap::from([
            (String::from("capable"), server(declared)),
            (String::from("plain"), server(BTreeMap::new())),
        ]);
        let mut resolved = resolve_agent_launches(
            &servers,
            &BTreeSet::new(),
            true,
            None,
            WorkspaceRefPolicy::Deny,
            &AgentSandboxResolution::Disabled,
        );
        let approval = crate::config::AgentApprovalSettings {
            classifier: Some(crate::config::ClassifierMode::Auto),
            classifier_model: Some(String::from("rubber_duck")),
            ..crate::config::AgentApprovalSettings::default()
        };
        apply_approval_classifier_settings(&mut resolved, &servers, &approval);

        let capable = resolved.agents.get("capable").expect("capable launch");
        assert_eq!(
            capable.env.get("EE_APPROVAL_CLASSIFIER"),
            Some(&String::from("auto")),
            "typed mode overrides the declared env"
        );
        assert_eq!(
            capable.env.get("EE_APPROVAL_CLASSIFIER_MODEL"),
            Some(&String::from("rubber_duck"))
        );
        let plain = resolved.agents.get("plain").expect("plain launch");
        assert!(
            !plain.env.contains_key("EE_APPROVAL_CLASSIFIER"),
            "ee never arms a server that did not declare the capability"
        );
    }

    #[test]
    fn agent_sandbox_template_populates_process_config() {
        let temp = tempfile::tempdir().unwrap();
        let settings = crate::config::AgentProcessSandboxSettings {
            mode: crate::config::AgentProcessSandboxMode::WorkspaceWrite,
            ..crate::config::AgentProcessSandboxSettings::default()
        };
        let sandbox = AgentSandboxResolution::from_settings(Some(temp.path()), &settings);
        assert!(matches!(sandbox, AgentSandboxResolution::Enabled(_)));
        let servers = BTreeMap::from([(String::from("a"), server(BTreeMap::new()))]);
        let resolved = resolve_agent_launches(
            &servers,
            &BTreeSet::new(),
            true,
            None,
            WorkspaceRefPolicy::Deny,
            &sandbox,
        );
        let config = resolved.agents.get("a").unwrap();
        let spec = config.sandbox.as_ref().expect("agent sandbox spec");
        assert_eq!(spec.workspace, std::fs::canonicalize(temp.path()).unwrap());
        assert_eq!(spec.network, ee_sandbox::NetworkAccess::Allow);
    }

    #[test]
    fn mcp_stdio_servers_get_the_agent_process_sandbox_or_are_disabled() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let stdio = |cwd: &std::path::Path| ee_mcp::McpServerConfig {
            id: String::from("mcp"),
            kind: ee_mcp::McpServerKind::Stdio(ee_mcp::StdioMcpConfig {
                command: String::from("server"),
                args: Vec::new(),
                env: BTreeMap::new(),
                cwd: Some(cwd.to_path_buf()),
                stderr_cap: 1024,
                sandbox: None,
            }),
            timeout_ms: 1000,
        };
        let mut configs = BTreeMap::from([
            (String::from("inside"), stdio(workspace.path())),
            (String::from("outside"), stdio(outside.path())),
        ]);
        let settings = crate::config::AgentProcessSandboxSettings {
            mode: crate::config::AgentProcessSandboxMode::WorkspaceWrite,
            ..crate::config::AgentProcessSandboxSettings::default()
        };
        apply_mcp_process_sandbox(&mut configs, &settings, Some(workspace.path()));

        let inside = configs.get("inside").expect("inside server");
        let ee_mcp::McpServerKind::Stdio(stdio) = &inside.kind else {
            panic!("stdio server");
        };
        assert!(stdio.sandbox.is_some(), "in-workspace MCP stdio server is contained");
        assert!(
            !configs.contains_key("outside"),
            "out-of-workspace MCP server fails closed instead of running unsandboxed"
        );
    }

    #[test]
    fn agent_process_policy_never_grants_the_trust_store_or_audit_log() {
        let settings = crate::config::AgentProcessSandboxSettings::default();
        let policy = agent_process_sandbox_policy(&settings);
        let Some(state) = dirs::state_dir() else {
            return;
        };
        let state_ee = state.join("ee");
        assert!(
            !policy.write_paths.iter().any(|path| path == &state_ee),
            "the state root must never be granted: {:?}",
            policy.write_paths
        );
        let trust_dir = state_ee.join("trust");
        let audit = state_ee.join("remote-audit.jsonl");
        for path in &policy.write_paths {
            assert!(
                !trust_dir.starts_with(path),
                "grant {} covers the trust store",
                path.display()
            );
            assert!(
                !audit.starts_with(path),
                "grant {} covers the remote audit log",
                path.display()
            );
        }
    }

    #[test]
    fn workspace_trust_env_is_always_explicit_and_stripped_from_config() {
        let mut env = BTreeMap::new();
        env.insert(
            "EE_WORKSPACE_TRUSTED".to_string(),
            ConfigSecretValue { layer: ConfigLayerKind::UserXdg, raw: String::from("1") },
        );
        let servers = BTreeMap::from([(String::from("a"), server(env))]);
        let untrusted = resolve_agent_launches(
            &servers,
            &BTreeSet::new(),
            false,
            None,
            WorkspaceRefPolicy::Deny,
            &AgentSandboxResolution::Disabled,
        );
        assert_eq!(
            untrusted.agents.get("a").expect("agent").env.get("EE_WORKSPACE_TRUSTED"),
            Some(&String::from("0")),
            "an untrusted workspace must override an inherited/configured trusted signal"
        );
        let trusted = resolve_agent_launches(
            &servers,
            &BTreeSet::new(),
            true,
            None,
            WorkspaceRefPolicy::Resolve,
            &AgentSandboxResolution::Disabled,
        );
        assert_eq!(
            trusted.agents.get("a").expect("agent").env.get("EE_WORKSPACE_TRUSTED"),
            Some(&String::from("1"))
        );
    }

    #[test]
    fn failed_agent_sandbox_fails_every_launch_closed() {
        let servers = BTreeMap::from([(String::from("a"), server(BTreeMap::new()))]);
        let sandbox = AgentSandboxResolution::Failed(String::from("sandbox unavailable"));
        let resolved = resolve_agent_launches(
            &servers,
            &BTreeSet::new(),
            true,
            None,
            WorkspaceRefPolicy::Deny,
            &sandbox,
        );
        assert!(resolved.agents.is_empty());
        assert_eq!(resolved.failures.get("a").map(String::as_str), Some("sandbox unavailable"));
    }

    #[test]
    fn failed_agent_sandbox_keeps_mcp_containment_fail_closed() {
        let sandbox = AgentSandboxResolution::Failed(String::from("sandbox unavailable"));
        let mcp = sandbox.mcp_process_sandbox().expect("failure must stay represented");
        let error = mcp.spec_for(None).expect_err("mcp spawn must fail closed");
        assert!(error.contains("sandbox unavailable"), "{error}");
    }

    #[test]
    fn plain_env_is_passed_through_and_secret_like_values_are_collected() {
        let mut env = BTreeMap::new();
        env.insert(
            "PLAIN".to_string(),
            ConfigSecretValue { layer: ConfigLayerKind::UserXdg, raw: String::from("value") },
        );
        env.insert(
            "API_TOKEN".to_string(),
            ConfigSecretValue { layer: ConfigLayerKind::UserXdg, raw: String::from("tok") },
        );
        let servers = BTreeMap::from([(String::from("a"), server(env))]);
        let resolved = resolve_agent_launches(
            &servers,
            &BTreeSet::new(),
            true,
            None,
            WorkspaceRefPolicy::Deny,
            &AgentSandboxResolution::Disabled,
        );
        let agent = resolved.agents.get("a").expect("agent");
        assert_eq!(agent.env.get("PLAIN"), Some(&String::from("value")));
        assert_eq!(resolved.secret_values, vec![String::from("tok")]);
        assert!(resolved.failures.is_empty());
    }

    #[test]
    fn unresolved_references_skip_the_agent() {
        let mut env = BTreeMap::new();
        env.insert(
            "API_TOKEN".to_string(),
            ConfigSecretValue {
                layer: ConfigLayerKind::UserXdg,
                raw: String::from("secret://missing"),
            },
        );
        let servers = BTreeMap::from([(String::from("a"), server(env))]);
        let resolved = resolve_agent_launches(
            &servers,
            &BTreeSet::new(),
            true,
            None,
            WorkspaceRefPolicy::Deny,
            &AgentSandboxResolution::Disabled,
        );
        assert!(resolved.agents.is_empty());
        assert!(resolved.failures.contains_key("a"));
    }

    #[test]
    fn workspace_defined_server_requires_workspace_trust() {
        let servers = BTreeMap::from([(String::from("a"), server(BTreeMap::new()))]);
        let workspace_servers = BTreeSet::from([String::from("a")]);
        let denied = resolve_agent_launches(
            &servers,
            &workspace_servers,
            false,
            None,
            WorkspaceRefPolicy::Deny,
            &AgentSandboxResolution::Disabled,
        );
        assert!(denied.agents.is_empty());
        assert!(denied.failures["a"].contains("workspace grant"));

        let allowed = resolve_agent_launches(
            &servers,
            &workspace_servers,
            true,
            None,
            WorkspaceRefPolicy::Deny,
            &AgentSandboxResolution::Disabled,
        );
        assert!(allowed.agents.contains_key("a"));
    }

    #[test]
    fn rubber_duck_settings_use_canonical_critic_env_and_mutual_exclusion() {
        let mut opencode = server(BTreeMap::new());
        opencode.command = String::from("/usr/bin/ee-agent-opencode");
        let mut openrouter = server(BTreeMap::new());
        openrouter.command = String::from("/usr/bin/ee-agent-openrouter");
        let mut third_party = server(BTreeMap::new());
        third_party.command = String::from("/usr/bin/claude");
        let servers = BTreeMap::from([
            (String::from("oc"), opencode),
            (String::from("or"), openrouter),
            (String::from("third"), third_party),
        ]);
        let mut resolved = resolve_agent_launches(
            &servers,
            &BTreeSet::new(),
            true,
            None,
            WorkspaceRefPolicy::Deny,
            &AgentSandboxResolution::Disabled,
        );
        let model_target = crate::config::RubberDuckSettings {
            enabled: true,
            target: crate::config::RubberDuckTarget::Model(String::from("kimi-k3")),
            timeout_ms: Some(5_000),
        };
        apply_rubber_duck_settings(&mut resolved, &model_target);
        for id in ["oc", "or", "third"] {
            let env = &resolved.agents[id].env;
            assert_eq!(
                env.get(ee_agent_protocol::provider_runtime::CRITIC_ENABLED_ENV)
                    .map(String::as_str),
                Some("1"),
                "{id} critic is enabled"
            );
            assert_eq!(
                env.get(ee_agent_protocol::provider_runtime::CRITIC_MODEL_ENV).map(String::as_str),
                Some("kimi-k3"),
                "{id} receives the selected model"
            );
            assert_eq!(
                env.get(ee_agent_protocol::provider_runtime::CRITIC_TIMEOUT_MS_ENV)
                    .map(String::as_str),
                Some("5000")
            );
            assert!(!env.contains_key("OPENCODE_RUBBER_DUCK_MODE"));
            assert!(!env.contains_key("OPENROUTER_RUBBER_DUCK_MODE"));
        }

        let auto = crate::config::RubberDuckSettings {
            enabled: true,
            target: crate::config::RubberDuckTarget::Auto,
            timeout_ms: None,
        };
        apply_rubber_duck_settings(&mut resolved, &auto);
        let env = &resolved.agents["oc"].env;
        assert_eq!(
            env.get(ee_agent_protocol::provider_runtime::CRITIC_MODEL_ENV).map(String::as_str),
            Some("auto")
        );
        assert!(!env.contains_key(ee_agent_protocol::provider_runtime::CRITIC_TIMEOUT_MS_ENV));

        for settings in [
            crate::config::RubberDuckSettings {
                enabled: true,
                target: crate::config::RubberDuckTarget::Agent(String::from("critic-agent")),
                timeout_ms: Some(5_000),
            },
            crate::config::RubberDuckSettings {
                enabled: false,
                target: crate::config::RubberDuckTarget::Auto,
                timeout_ms: Some(5_000),
            },
        ] {
            apply_rubber_duck_settings(&mut resolved, &settings);
            let env = &resolved.agents["or"].env;
            assert_eq!(
                env.get(ee_agent_protocol::provider_runtime::CRITIC_ENABLED_ENV)
                    .map(String::as_str),
                Some("0")
            );
            assert!(!env.contains_key(ee_agent_protocol::provider_runtime::CRITIC_MODEL_ENV));
            assert!(!env.contains_key(ee_agent_protocol::provider_runtime::CRITIC_TIMEOUT_MS_ENV));
        }
    }
}
