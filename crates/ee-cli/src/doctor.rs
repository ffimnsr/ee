//! `ee doctor` command.
use std::fmt::Write as _;
use std::path::PathBuf;

use super::language_cmd::print_language_query_diagnostics;
use super::*;

// ── Subcommand handlers ───────────────────────────────────────────────────────

pub(crate) fn doctor_report(config_path: Option<&PathBuf>) -> String {
    let mut report = String::new();
    writeln!(&mut report, "ee doctor").unwrap();
    writeln!(&mut report, "─────────").unwrap();

    if let Some(explicit) = config_path {
        let status = if explicit.exists() { "found" } else { "not found" };
        writeln!(&mut report, "  --config {explicit:?}  [{status}]").unwrap();
    } else {
        let search_report = config::config_search_report(None);
        writeln!(&mut report, "  anchor {:?}", search_report.anchor).unwrap();
        writeln!(&mut report, "  layers (low -> high)").unwrap();
        for layer in search_report.layers {
            let status = if layer.loaded {
                "loaded"
            } else if layer.exists {
                "skipped"
            } else {
                "not found"
            };
            write!(&mut report, "  {:?}  [{}] [{}]", layer.path, layer.kind.label(), status)
                .unwrap();
            if let Some(root) = layer.root {
                write!(&mut report, " [root={root}]").unwrap();
            }
            if let Some(note) = layer.note {
                write!(&mut report, " {note}").unwrap();
            }
            writeln!(&mut report).unwrap();
        }
        if !search_report.editorconfig_applies {
            writeln!(
                &mut report,
                "  .editorconfig  [file-specific] [not evaluated without file path]"
            )
            .unwrap();
        }
    }

    writeln!(&mut report).unwrap();
    writeln!(&mut report, "  provider runtime settings").unwrap();
    let provider_lines = provider_runtime_lines(
        &config::load_config(config_path.map(PathBuf::as_path)).agents.servers,
    );
    if provider_lines.is_empty() {
        writeln!(&mut report, "  none").unwrap();
    } else {
        for line in provider_lines {
            writeln!(&mut report, "  {line}").unwrap();
        }
    }

    writeln!(&mut report).unwrap();
    writeln!(&mut report, "  agents, MCP, and trust").unwrap();
    #[cfg(feature = "agents")]
    {
        let settings = config::load_config(config_path.map(PathBuf::as_path));
        let cwd = std::env::current_dir()
            .ok()
            .map(|path| {
                crate::workspace_root::resolve_existing_workspace_root(&path).unwrap_or(path)
            })
            .unwrap_or_default();
        // Legacy config and middleware notes live in the shared report so the
        // CLI and TUI print each line exactly once.
        let diagnostics = agent_diagnostics_report(&settings, &cwd, &Default::default());
        for line in diagnostics.lines {
            writeln!(&mut report, "  {line}").unwrap();
        }
    }
    #[cfg(not(feature = "agents"))]
    writeln!(&mut report, "  unavailable in this build").unwrap();

    writeln!(&mut report).unwrap();
    writeln!(&mut report, "  log files").unwrap();
    for candidate in logs::discover_log_paths() {
        let status = if candidate.path.is_file() { "found" } else { "not found" };
        writeln!(&mut report, "  {:?}  [{}] [{}]", candidate.path, candidate.label, status)
            .unwrap();
    }

    report
}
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
    cwd: &std::path::Path,
    config_root: Option<&std::path::Path>,
) -> (Vec<String>, bool) {
    middleware_report_lines_with_trust(
        cwd,
        config_root,
        crate::workspace_trust::workspace_path_is_trusted(cwd),
    )
}

fn middleware_report_lines_with_trust(
    cwd: &std::path::Path,
    config_root: Option<&std::path::Path>,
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

/// Deprecation notes for the out-of-band provider files that pre-date typed
/// `[agents.servers.<id>]` runtime settings. `config_dir` is the platform
/// config root (usually `$XDG_CONFIG_HOME`).
fn provider_runtime_lines(
    servers: &std::collections::BTreeMap<String, crate::config::AgentServerSettings>,
) -> Vec<String> {
    servers
        .iter()
        .filter_map(|(id, server)| {
            let runtime = &server.runtime;
            if runtime.is_empty() {
                return None;
            }
            let mut parts = Vec::new();
            if let Some(model) = &runtime.model {
                parts.push(format!("model={model}"));
            }
            if runtime.base_url.is_some() {
                // Never print the URL: a deliberately configured endpoint may
                // carry query data. Presence is enough for a health report.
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
            Some(format!("provider {id}: {}", parts.join(" ")))
        })
        .collect()
}

fn legacy_agent_config_notes(config_dir: Option<&std::path::Path>) -> Vec<String> {
    let Some(directory) = config_dir else {
        return Vec::new();
    };
    let agents = directory.join("ee").join("agents");
    let mut notes = Vec::new();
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
            notes.push(format!(
                "{} [deprecated] move {replacement} into typed [agents.servers.<id>] config",
                path.display()
            ));
        }
    }
    notes
}

/// Shared agent/MCP/trust diagnostics used by `ee doctor` and the Agents
/// TUI `/doctor` report.
#[cfg(feature = "agents")]
#[derive(Debug, Default)]
pub(crate) struct AgentDiagnosticsReport {
    pub(crate) lines: Vec<String>,
    pub(crate) problems: Vec<String>,
}

#[cfg(feature = "agents")]
pub(crate) fn agent_diagnostics_report(
    settings: &crate::config::EditorSettings,
    cwd: &std::path::Path,
    extra_failures: &std::collections::BTreeMap<String, String>,
) -> AgentDiagnosticsReport {
    use std::collections::BTreeSet;

    let mut report = AgentDiagnosticsReport::default();
    let workspace = crate::workspace_root::resolve_existing_workspace_root(cwd)
        .unwrap_or_else(|_| cwd.to_path_buf());
    let decision = crate::workspace_trust::WorkspaceTrustStore::default_for(&workspace)
        .ok()
        .and_then(|store| store.decision().ok().flatten());
    report.lines.push(format!(
        "workspace {} trust={}",
        workspace.display(),
        match decision {
            Some(crate::workspace_trust::WorkspaceTrustDecision::Trusted) => "trusted",
            Some(crate::workspace_trust::WorkspaceTrustDecision::Untrusted) => "untrusted",
            None => "undecided",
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
        // Typed `[agents.servers.<id>]` values now own every field these files
        // used to configure. Keep the file visible as a migration hint without
        // failing doctor for an otherwise healthy setup.
        report.lines.push(format!("legacy config: {note}"));
    }
    report
}

pub(crate) fn cmd_doctor(config_path: Option<&PathBuf>, json: bool) {
    let base_report = doctor_report(config_path);
    let sandbox_report = terminal_sandbox_report();
    #[cfg(feature = "agents")]
    let problems = {
        let settings = config::load_config(config_path.map(PathBuf::as_path));
        let cwd = std::env::current_dir().unwrap_or_default();
        agent_diagnostics_report(&settings, &cwd, &Default::default()).problems
    };
    #[cfg(not(feature = "agents"))]
    let problems = Vec::new();
    if json {
        let payload = serde_json::json!({
            "ok": problems.is_empty(),
            "config_report": base_report,
            "terminal_sandbox": sandbox_report,
            "problems": problems,
        });
        match serde_json::to_string_pretty(&payload) {
            Ok(text) => println!("{text}"),
            Err(error) => {
                print_cli_error(&format!("cannot render doctor JSON: {error}"));
                std::process::exit(1);
            }
        }
        if !problems.is_empty() {
            std::process::exit(1);
        }
        return;
    }
    print!("{base_report}");
    print!("{sandbox_report}");
    println!();
    print_language_query_diagnostics();
    println!();
    if problems.is_empty() {
        println!("No problems detected.");
    } else {
        for problem in &problems {
            print_cli_error(problem);
        }
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
