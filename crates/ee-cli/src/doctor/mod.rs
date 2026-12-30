//! `ee doctor` command and shared diagnostics helpers.
mod render;

use std::path::{Path, PathBuf};

use super::language_cmd::{AvailableGrammar, available_grammars};
use super::plugins_cmd::{PluginListRow, available_plugins_for_workspace};
use super::runtime_cmd::CliColor;
use super::*;

pub(crate) use render::render_doctor_report;

// ── Structured report model ───────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspaceTrustState {
    Trusted,
    Untrusted,
    Undecided,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExplicitConfigStatus {
    pub(crate) path: PathBuf,
    pub(crate) exists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoadedConfigEntry {
    pub(crate) path: PathBuf,
    pub(crate) label: String,
}

#[cfg(feature = "agents")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentServerEntry {
    pub(crate) id: String,
    pub(crate) is_default: bool,
    pub(crate) scope: &'static str,
    pub(crate) command: String,
    pub(crate) protocol: String,
    pub(crate) runtime_details: Vec<String>,
}

#[cfg(feature = "agents")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum McpTrustState {
    Trusted,
    NotTrusted,
    Unreadable,
}

#[cfg(feature = "agents")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpServerEntry {
    pub(crate) id: String,
    pub(crate) trust: McpTrustState,
}

#[cfg(feature = "agents")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MiddlewareFileStatus {
    Valid(String),
    TrustGated,
    Invalid(String),
}

#[cfg(feature = "agents")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MiddlewareEntry {
    pub(crate) path: PathBuf,
    pub(crate) scope: &'static str,
    pub(crate) status: MiddlewareFileStatus,
}

#[cfg(feature = "agents")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LegacyConfigEntry {
    pub(crate) path: PathBuf,
    pub(crate) replacement: &'static str,
}

#[cfg(feature = "agents")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentsSection {
    pub(crate) enabled: bool,
    pub(crate) default_agent: Option<String>,
    pub(crate) servers: Vec<AgentServerEntry>,
    pub(crate) mcp_proxy_enabled: bool,
    pub(crate) mcp_servers: Vec<McpServerEntry>,
    pub(crate) middleware: Vec<MiddlewareEntry>,
    pub(crate) middleware_effective: Option<String>,
    pub(crate) legacy_configs: Vec<LegacyConfigEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SandboxEntry {
    pub(crate) backend: &'static str,
    pub(crate) available: bool,
    pub(crate) detail: Option<String>,
    pub(crate) setuid: bool,
    pub(crate) linux_hint: bool,
    pub(crate) terminal_mode: Option<&'static str>,
    pub(crate) agent_process_mode: Option<&'static str>,
    pub(crate) summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PluginsSection {
    pub(crate) available: Vec<PluginListRow>,
    pub(crate) error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LogFileEntry {
    pub(crate) path: PathBuf,
    pub(crate) label: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DoctorReport {
    pub(crate) workspace: PathBuf,
    pub(crate) workspace_trust: WorkspaceTrustState,
    pub(crate) explicit_config: Option<ExplicitConfigStatus>,
    pub(crate) loaded_configs: Vec<LoadedConfigEntry>,
    #[cfg(feature = "agents")]
    pub(crate) agents: AgentsSection,
    pub(crate) sandbox: SandboxEntry,
    pub(crate) git_tools: crate::git_tools::GitToolsStatus,
    pub(crate) plugins: PluginsSection,
    pub(crate) grammars: Vec<AvailableGrammar>,
    pub(crate) log_files: Vec<LogFileEntry>,
    pub(crate) problems: Vec<String>,
}

// ── Collection & command entry points ─────────────────────────────────────────

fn resolve_workspace_root() -> PathBuf {
    std::env::current_dir()
        .ok()
        .map(|path| crate::workspace_root::resolve_existing_workspace_root(&path).unwrap_or(path))
        .unwrap_or_default()
}

fn friendly_config_layer_label(layer: &config::ConfigLayerReport) -> String {
    match layer.kind {
        config::ConfigLayerKind::System => String::from("system"),
        config::ConfigLayerKind::UserXdg => String::from("user"),
        config::ConfigLayerKind::UserLegacy => String::from("user legacy"),
        config::ConfigLayerKind::Ancestor => {
            if layer.note.as_deref() == Some("standard MCP JSON") {
                String::from("workspace MCP")
            } else {
                String::from("workspace")
            }
        }
    }
}

fn workspace_trust_state(workspace: &Path) -> WorkspaceTrustState {
    let decision = crate::workspace_trust::WorkspaceTrustStore::default_for(workspace)
        .ok()
        .and_then(|store| store.decision().ok().flatten());
    match decision {
        Some(crate::workspace_trust::WorkspaceTrustDecision::Trusted) => {
            WorkspaceTrustState::Trusted
        }
        Some(crate::workspace_trust::WorkspaceTrustDecision::Untrusted) => {
            WorkspaceTrustState::Untrusted
        }
        None => WorkspaceTrustState::Undecided,
    }
}

fn collect_doctor_report(config_path: Option<&PathBuf>) -> DoctorReport {
    let workspace = resolve_workspace_root();
    let workspace_trust = workspace_trust_state(&workspace);
    let workspace_trusted = workspace_trust == WorkspaceTrustState::Trusted;
    let settings = config::load_config(config_path.map(PathBuf::as_path));

    let (explicit_config, loaded_configs) = if let Some(explicit) = config_path {
        (Some(ExplicitConfigStatus { path: explicit.clone(), exists: explicit.exists() }), vec![])
    } else {
        let search_report = config::config_search_report(None);
        let loaded = search_report
            .layers
            .iter()
            .filter(|layer| layer.loaded)
            .map(|layer| LoadedConfigEntry {
                path: layer.path.clone(),
                label: friendly_config_layer_label(layer),
            })
            .collect();
        (None, loaded)
    };

    let mut problems = Vec::new();

    let probe = ee_sandbox::cached_probe();
    #[cfg(feature = "agents")]
    let (terminal_mode, agent_process_mode) = (
        Some(settings.agents.sandbox.terminal.mode.label()),
        Some(settings.agents.sandbox.agent_process.mode.label()),
    );
    #[cfg(not(feature = "agents"))]
    let (terminal_mode, agent_process_mode) = (None, None);

    let sandbox = SandboxEntry {
        backend: probe.backend.label(),
        available: probe.available,
        detail: if probe.available { None } else { probe.error.clone() },
        setuid: probe.setuid,
        linux_hint: cfg!(target_os = "linux") && !probe.available,
        terminal_mode,
        agent_process_mode,
        summary: probe.summary(),
    };

    #[cfg(feature = "agents")]
    let agents = collect_agents_section(
        &settings,
        &workspace,
        workspace_trusted,
        probe.available,
        &mut problems,
    );

    let plugins = match available_plugins_for_workspace(&workspace) {
        Ok(available) => PluginsSection { available, error: None },
        Err(error) => {
            problems.push(format!("plugin discovery failed: {error}"));
            PluginsSection { available: Vec::new(), error: Some(error) }
        }
    };

    // Configure runtime loader overrides so installed user/workspace grammars
    // are visible to `ee doctor`, then collect only loaded grammars.
    if let Err(error) = config::configure_runtime_loader_for_file(None, workspace_trusted) {
        problems.push(format!("runtime grammar config failed: {error}"));
    }
    let grammars = available_grammars();
    let git_tools = crate::git_tools::GitToolsStatus::detect();

    // Only surface log files that actually exist on disk.
    let log_files = logs::discover_log_paths()
        .into_iter()
        .filter(|candidate| candidate.path.is_file())
        .map(|candidate| LogFileEntry { path: candidate.path, label: candidate.label })
        .collect();

    DoctorReport {
        workspace,
        workspace_trust,
        explicit_config,
        loaded_configs,
        #[cfg(feature = "agents")]
        agents,
        sandbox,
        git_tools,
        plugins,
        grammars,
        log_files,
        problems,
    }
}

#[cfg(feature = "agents")]
fn collect_agents_section(
    settings: &crate::config::EditorSettings,
    workspace: &Path,
    workspace_trusted: bool,
    sandbox_available: bool,
    problems: &mut Vec<String>,
) -> AgentsSection {
    use std::collections::BTreeSet;

    let servers = settings
        .agents
        .servers
        .iter()
        .map(|(id, server)| {
            let scope =
                if settings.agents.workspace_servers.contains(id) { "workspace" } else { "user" };
            let protocol = format!("{:?}", server.protocol.preference()).to_ascii_lowercase();
            AgentServerEntry {
                id: id.clone(),
                is_default: settings.agents.default_agent.as_deref() == Some(id.as_str()),
                scope,
                command: ee_agent_host::redact::redact_secret_values(&server.command, &[]),
                protocol,
                runtime_details: provider_runtime_parts(&server.runtime),
            }
        })
        .collect();

    let configured_mcp: BTreeSet<&String> = settings.mcp.servers.keys().collect();
    let mcp_servers = match crate::mcp_trust::McpTrustStore::default_for(workspace)
        .and_then(|store| store.load())
    {
        Ok(trust) => configured_mcp
            .into_iter()
            .map(|id| {
                let granted = trust.grants().iter().any(|grant| &grant.server == id);
                McpServerEntry {
                    id: id.clone(),
                    trust: if granted { McpTrustState::Trusted } else { McpTrustState::NotTrusted },
                }
            })
            .collect(),
        Err(error) => {
            problems.push(format!("MCP trust store cannot be read: {error}"));
            configured_mcp
                .into_iter()
                .map(|id| McpServerEntry { id: id.clone(), trust: McpTrustState::Unreadable })
                .collect()
        }
    };

    if settings.agents.sandbox.agent_process.mode != crate::config::AgentProcessSandboxMode::Off
        && !sandbox_available
        && settings.agents.sandbox.agent_process.on_unavailable
            != crate::config::SandboxUnavailable::Warn
    {
        problems.push(String::from(
            "agents.sandbox.agent_process is enabled but the sandbox backend is unavailable",
        ));
    }

    let config_root = crate::config::xi_core_config_dir();
    let diagnostics = ee_agent_orchestrator::middleware::diagnose(
        workspace,
        std::slice::from_ref(&workspace.to_path_buf()),
        config_root.as_deref(),
        workspace_trusted,
    );
    let mut middleware = Vec::new();
    let mut middleware_invalid = false;
    for file in &diagnostics.files {
        let status = if file.gated {
            MiddlewareFileStatus::TrustGated
        } else if let Some(error) = &file.error {
            middleware_invalid = true;
            MiddlewareFileStatus::Invalid(error.clone())
        } else {
            MiddlewareFileStatus::Valid(middleware_summary(file.spec.as_ref()))
        };
        middleware.push(MiddlewareEntry {
            path: file.path.clone(),
            scope: file.scope.label(),
            status,
        });
    }
    if middleware_invalid {
        problems.push(String::from("middleware configuration is invalid"));
    }
    let middleware_effective =
        (!diagnostics.files.is_empty()).then(|| middleware_summary(diagnostics.effective.as_ref()));

    let legacy_configs = legacy_agent_config_entries(dirs::config_dir().as_deref());

    AgentsSection {
        enabled: settings.agents.enabled,
        default_agent: settings.agents.default_agent.clone(),
        servers,
        mcp_proxy_enabled: settings.mcp.proxy.enabled,
        mcp_servers,
        middleware,
        middleware_effective,
        legacy_configs,
    }
}

#[cfg(test)]
pub(crate) fn doctor_report(config_path: Option<&PathBuf>) -> String {
    let report = collect_doctor_report(config_path);
    render_doctor_report(&report, CliColor::plain())
}

pub(crate) fn cmd_doctor(config_path: Option<&PathBuf>, json: bool) {
    let report = collect_doctor_report(config_path);
    if json {
        let plain_report = render_doctor_report(&report, CliColor::plain());
        let payload = serde_json::json!({
            "ok": report.problems.is_empty(),
            "config_report": plain_report,
            "terminal_sandbox": report.sandbox.summary,
            "git_tools_configured": report.git_tools.configured(),
            "plugins": report.plugins.available,
            "grammars": report.grammars,
            "problems": report.problems,
        });
        match serde_json::to_string_pretty(&payload) {
            Ok(text) => println!("{text}"),
            Err(error) => {
                print_cli_error(&format!("cannot render doctor JSON: {error}"));
                std::process::exit(1);
            }
        }
        if !report.problems.is_empty() {
            std::process::exit(1);
        }
        return;
    }

    print!("{}", render_doctor_report(&report, CliColor::for_stdout()));
    if !report.problems.is_empty() {
        std::process::exit(1);
    }
}

// ── Shared helpers (used by TUI `/doctor` and unit tests) ─────────────────────

#[cfg(test)]
pub(crate) fn terminal_sandbox_report() -> String {
    let probe = ee_sandbox::cached_probe();
    let mut report = format!("  terminal sandbox: {}\n", probe.summary());
    if cfg!(target_os = "linux") && !probe.available {
        report.push_str(
            "    Ubuntu 23.10+: install bubblewrap and the bwrap-userns-restrict AppArmor profile\n",
        );
    }
    if probe.setuid {
        report
            .push_str("    setuid bwrap is rejected; install the non-setuid bubblewrap package\n");
    }
    report
}

/// One line per middleware file plus the merged effective hook summary.
/// The boolean is true when any file failed to parse or validate.
#[cfg(feature = "agents")]
pub(crate) fn middleware_report_lines(
    cwd: &Path,
    config_root: Option<&Path>,
) -> (Vec<String>, bool) {
    middleware_report_lines_with_trust(
        cwd,
        config_root,
        crate::workspace_trust::workspace_path_is_trusted(cwd),
    )
}

#[cfg(feature = "agents")]
fn middleware_report_lines_with_trust(
    cwd: &Path,
    config_root: Option<&Path>,
    workspace_trusted: bool,
) -> (Vec<String>, bool) {
    let diagnostics = ee_agent_orchestrator::middleware::diagnose(
        cwd,
        std::slice::from_ref(&cwd.to_path_buf()),
        config_root,
        workspace_trusted,
    );
    let mut lines = Vec::new();
    let mut invalid = false;
    if diagnostics.files.is_empty() {
        lines.push(String::from("none configured"));
    }
    for file in &diagnostics.files {
        if file.gated {
            lines.push(format!(
                "{} [{}] [trust-gated] workspace is not trusted",
                file.path.display(),
                file.scope.label()
            ));
        } else if let Some(error) = &file.error {
            invalid = true;
            lines.push(format!(
                "{} [{}] [invalid] {error}",
                file.path.display(),
                file.scope.label()
            ));
        } else {
            lines.push(format!(
                "{} [{}] {}",
                file.path.display(),
                file.scope.label(),
                middleware_summary(file.spec.as_ref())
            ));
        }
    }
    lines.push(format!("effective: {}", middleware_summary(diagnostics.effective.as_ref())));
    (lines, invalid)
}

#[cfg(feature = "agents")]
fn middleware_summary(spec: Option<&ee_agent_orchestrator::middleware::MiddlewareSpec>) -> String {
    let Some(spec) = spec else { return String::from("none") };
    let mut parts = Vec::new();
    if let Some(threshold) = spec.warn_no_artifact_after_calls {
        parts.push(format!("no_artifact_after={threshold}"));
    }
    if !spec.hint_on_error_signature.is_empty() {
        parts.push(format!("hints={}", spec.hint_on_error_signature.len()));
    }
    if spec.verify_after_write {
        parts.push(String::from("verify_after_write"));
    }
    if parts.is_empty() { String::from("empty") } else { parts.join(" ") }
}

/// Safe summary tokens for typed `[agents.servers.<id>]` runtime overrides.
/// Never prints the raw endpoint URL since it may contain query parameters.
#[cfg(feature = "agents")]
fn provider_runtime_parts(runtime: &ee_agent_protocol::RuntimeOverrides) -> Vec<String> {
    if runtime.is_empty() {
        return Vec::new();
    }
    let mut parts = Vec::new();
    if let Some(model) = &runtime.model {
        parts.push(format!("model={model}"));
    }
    if runtime.base_url.is_some() {
        parts.push(String::from("base_url=set"));
    }
    if let Some(mode) = &runtime.compaction_mode {
        parts.push(format!("compaction={mode}"));
    }
    if runtime.timeout_ms.is_some()
        || runtime.headers_timeout_ms.is_some()
        || runtime.chunk_timeout_ms.is_some()
    {
        parts.push(String::from("timeouts=set"));
    }
    if runtime.retry_max_attempts.is_some()
        || runtime.retry_base_delay_ms.is_some()
        || runtime.retry_max_delay_ms.is_some()
    {
        parts.push(String::from("retry=set"));
    }
    parts
}

#[cfg(all(test, feature = "agents"))]
fn provider_runtime_lines(
    servers: &std::collections::BTreeMap<String, crate::config::AgentServerSettings>,
) -> Vec<String> {
    servers
        .iter()
        .filter_map(|(id, server)| {
            let parts = provider_runtime_parts(&server.runtime);
            (!parts.is_empty()).then(|| format!("provider {id}: {}", parts.join(" ")))
        })
        .collect()
}

#[cfg(feature = "agents")]
fn legacy_agent_config_entries(config_dir: Option<&Path>) -> Vec<LegacyConfigEntry> {
    let Some(directory) = config_dir else {
        return Vec::new();
    };
    let agents = directory.join("ee").join("agents");
    let mut entries = Vec::new();
    for (file, replacement) in [
        (
            ee_agent_protocol::provider_runtime::LEGACY_OPENCODE_CONFIG_FILE,
            "model, compaction_mode, timeouts, and retry settings",
        ),
        (
            ee_agent_protocol::provider_runtime::LEGACY_OPENROUTER_CONFIG_FILE,
            "model, base_url, compaction_mode, timeouts, and retry settings",
        ),
    ] {
        let path = agents.join(file);
        if path.exists() {
            entries.push(LegacyConfigEntry { path, replacement });
        }
    }
    entries
}

#[cfg(feature = "agents")]
fn legacy_agent_config_notes(config_dir: Option<&Path>) -> Vec<String> {
    legacy_agent_config_entries(config_dir)
        .into_iter()
        .map(|entry| {
            format!(
                "{} [deprecated] move {} into typed [agents.servers.<id>] config",
                entry.path.display(),
                entry.replacement
            )
        })
        .collect()
}

/// Shared agent/MCP/trust diagnostics used by the Agents TUI `/doctor` report.
#[cfg(feature = "agents")]
#[derive(Debug, Default)]
pub(crate) struct AgentDiagnosticsReport {
    pub(crate) lines: Vec<String>,
    pub(crate) problems: Vec<String>,
}

#[cfg(feature = "agents")]
pub(crate) fn agent_diagnostics_report(
    settings: &crate::config::EditorSettings,
    cwd: &Path,
    extra_failures: &std::collections::BTreeMap<String, String>,
) -> AgentDiagnosticsReport {
    use std::collections::BTreeSet;

    let mut report = AgentDiagnosticsReport::default();
    let workspace = crate::workspace_root::resolve_existing_workspace_root(cwd)
        .unwrap_or_else(|_| cwd.to_path_buf());
    report.lines.push(format!(
        "workspace {} trust={}",
        workspace.display(),
        match workspace_trust_state(&workspace) {
            WorkspaceTrustState::Trusted => "trusted",
            WorkspaceTrustState::Untrusted => "untrusted",
            WorkspaceTrustState::Undecided => "undecided",
        }
    ));

    let servers = &settings.agents.servers;
    report.lines.push(format!(
        "agents enabled={} default={} servers={}",
        settings.agents.enabled,
        settings.agents.default_agent.as_deref().unwrap_or("none"),
        servers.len()
    ));
    if settings.agents.enabled && servers.is_empty() {
        // Fresh-install state is not a failure: the TUI opens a setup picker and
        // the CLI wizard can configure an agent. Keep doctor exit 0 here.
        report.lines.push(String::from(
            "agents: no server configured; press Ctrl-K in the TUI or run `ee agent setup`",
        ));
    }
    for (id, server) in servers {
        let protocol = server.protocol.preference();
        // Root scope is not the config layer: every configured agent is
        // launched with the workspace as its root, while the layer only says
        // where the server definition came from. Keep the two facts distinct
        // so a user-scoped server never reads as "workspace roots: no".
        let scope =
            if settings.agents.workspace_servers.contains(id) { "workspace" } else { "user" };
        report.lines.push(format!(
            "agent {id}: command={} protocol={protocol:?} scope={scope} roots=workspace:yes",
            ee_agent_host::redact::redact_secret_values(&server.command, &[]),
        ));
    }
    for (id, message) in extra_failures {
        report.problems.push(format!("agent `{id}` launch failed: {message}"));
    }

    let configured_mcp: BTreeSet<&String> = settings.mcp.servers.keys().collect();
    report.lines.push(format!(
        "mcp servers={} proxy={}",
        configured_mcp.len(),
        if settings.mcp.proxy.enabled { "enabled" } else { "disabled" }
    ));
    match crate::mcp_trust::McpTrustStore::default_for(&workspace).and_then(|store| store.load()) {
        Ok(trust) => {
            for id in configured_mcp {
                let granted = trust.grants().iter().any(|grant| &grant.server == id);
                report
                    .lines
                    .push(format!("mcp {id}: {}", if granted { "trusted" } else { "not trusted" }));
            }
        }
        Err(error) => report.problems.push(format!("MCP trust store cannot be read: {error}")),
    }

    let probe = ee_sandbox::cached_probe();
    report.lines.push(format!(
        "sandbox: {} (terminal={:?}, agent-process={:?})",
        probe.summary(),
        settings.agents.sandbox.terminal.mode,
        settings.agents.sandbox.agent_process.mode
    ));
    if settings.agents.sandbox.agent_process.mode != crate::config::AgentProcessSandboxMode::Off
        && !probe.available
        && settings.agents.sandbox.agent_process.on_unavailable
            != crate::config::SandboxUnavailable::Warn
    {
        report.problems.push(String::from(
            "agents.sandbox.agent_process is enabled but the sandbox backend is unavailable",
        ));
    }

    let config_root = crate::config::xi_core_config_dir();
    let (middleware, invalid) = middleware_report_lines(&workspace, config_root.as_deref());
    if invalid {
        report.problems.push(String::from("middleware configuration is invalid"));
    }
    for line in middleware {
        report.lines.push(format!("middleware: {line}"));
    }
    for note in legacy_agent_config_notes(dirs::config_dir().as_deref()) {
        report.lines.push(format!("legacy config: {note}"));
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "agents")]
    #[test]
    fn fresh_install_with_zero_servers_reports_a_hint_not_a_problem() {
        let temp = tempfile::tempdir().unwrap();
        let mut settings = crate::config::EditorSettings::default();
        settings.agents.enabled = true;
        settings.agents.servers.clear();

        let report = agent_diagnostics_report(&settings, temp.path(), &Default::default());

        assert!(
            !report.problems.iter().any(|problem| problem.contains("no [agents.servers]")),
            "zero servers must not fail doctor: {:?}",
            report.problems
        );
        assert!(
            report.lines.iter().any(|line| line
                .contains("no server configured; press Ctrl-K in the TUI or run `ee agent setup`")),
            "{:?}",
            report.lines
        );
    }

    #[cfg(feature = "agents")]
    #[test]
    fn agent_scope_reports_layer_separately_from_workspace_roots() {
        let temp = tempfile::tempdir().unwrap();
        let mut settings = crate::config::EditorSettings::default();
        settings.agents.enabled = true;
        for id in ["user-agent", "workspace-agent"] {
            settings.agents.servers.insert(
                id.to_string(),
                crate::config::AgentServerSettings {
                    label: None,
                    command: format!("{id}-bin"),
                    args: Vec::new(),
                    env: Default::default(),
                    cwd: None,
                    protocol: crate::config::AgentProtocol::Auto,
                    mcp_servers: None,
                    runtime: Default::default(),
                },
            );
        }
        settings.agents.workspace_servers.insert(String::from("workspace-agent"));

        let report = agent_diagnostics_report(&settings, temp.path(), &Default::default());
        let text = report.lines.join("\n");
        assert!(
            text.contains("agent user-agent: command=user-agent-bin protocol=Auto scope=user roots=workspace:yes"),
            "{text}"
        );
        assert!(
            text.contains("agent workspace-agent: command=workspace-agent-bin protocol=Auto scope=workspace roots=workspace:yes"),
            "{text}"
        );
    }

    #[test]
    fn terminal_sandbox_report_names_the_backend() {
        let report = terminal_sandbox_report();
        assert!(report.contains("terminal sandbox:"));
        assert!(report.contains("bubblewrap") || report.contains("seatbelt"));
    }

    #[cfg(feature = "agents")]
    #[test]
    fn provider_runtime_lines_report_presence_without_endpoint_values() {
        let runtime = ee_agent_protocol::RuntimeOverrides {
            model: Some(String::from("gpt-test")),
            base_url: Some(String::from("https://proxy.test/v1?token=secret")),
            compaction_mode: Some(String::from("auto")),
            timeout_ms: Some(1000),
            retry_max_attempts: Some(2),
            ..Default::default()
        };
        let servers = std::collections::BTreeMap::from([(
            String::from("provider"),
            crate::config::AgentServerSettings {
                label: None,
                command: String::from("ee-agent-openrouter"),
                args: Vec::new(),
                env: Default::default(),
                cwd: None,
                protocol: crate::config::AgentProtocol::V1,
                mcp_servers: None,
                runtime,
            },
        )]);
        let lines = provider_runtime_lines(&servers);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("model=gpt-test"), "{}", lines[0]);
        assert!(lines[0].contains("base_url=set"), "{}", lines[0]);
        assert!(!lines[0].contains("token=secret"), "{}", lines[0]);
        assert!(lines[0].contains("timeouts=set"), "{}", lines[0]);
        assert!(lines[0].contains("retry=set"), "{}", lines[0]);
    }

    #[cfg(feature = "agents")]
    #[test]
    fn middleware_report_merges_user_and_workspace_rules_and_flags_invalid() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let config = temp.path().join("config");
        std::fs::create_dir_all(workspace.join(".agents")).unwrap();
        std::fs::write(workspace.join(".agents/middleware.toml"), "verify_after_write = true\n")
            .unwrap();
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("middleware.toml"), "warn_no_artifact_after_calls = 5\n")
            .unwrap();

        let (lines, invalid) = middleware_report_lines_with_trust(&workspace, Some(&config), true);
        assert!(!invalid);
        assert!(lines.iter().any(|line| line.contains("[user]")), "{lines:?}");
        assert!(lines.iter().any(|line| line.contains("[workspace]")), "{lines:?}");
        let effective = lines.iter().find(|line| line.starts_with("effective:")).unwrap();
        assert!(effective.contains("no_artifact_after=5"), "{effective}");
        assert!(effective.contains("verify_after_write"), "{effective}");

        std::fs::write(workspace.join(".agents/middleware.toml"), "unknown = true\n").unwrap();
        let (lines, invalid) = middleware_report_lines_with_trust(&workspace, Some(&config), true);
        assert!(invalid, "{lines:?}");
        assert!(lines.iter().any(|line| line.contains("[invalid]")), "{lines:?}");
    }

    #[cfg(feature = "agents")]
    #[test]
    fn legacy_agent_config_notes_name_only_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        let agents = temp.path().join("ee").join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        assert!(legacy_agent_config_notes(Some(temp.path())).is_empty());

        let path = agents.join(ee_agent_protocol::provider_runtime::LEGACY_OPENCODE_CONFIG_FILE);
        std::fs::write(&path, "{}").unwrap();
        let notes = legacy_agent_config_notes(Some(temp.path()));
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("deprecated"), "{}", notes[0]);
        assert!(notes[0].contains("agents.servers"), "{}", notes[0]);
    }
}
