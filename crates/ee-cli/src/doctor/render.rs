//! Clean, organized, ANSI-highlighted renderer for `ee doctor`.

use std::fmt::Write as _;

use crate::runtime_cmd::CliColor;

use super::*;

const LABEL_WIDTH: usize = 10;

/// Render a collected [`DoctorReport`] for human consumption.
///
/// Pass [`CliColor::for_stdout()`] for interactive terminals or
/// [`CliColor::plain()`] for piped/JSON/test output.
pub(crate) fn render_doctor_report(report: &DoctorReport, color: CliColor) -> String {
    let mut out = String::new();

    // Title
    let version = concat!("v", env!("CARGO_PKG_VERSION"));
    let title_plain = format!("ee doctor  {version}");
    writeln!(&mut out, "{}  {}", color.bold_cyan("ee doctor"), color.dim(version)).unwrap();
    writeln!(&mut out, "{}", color.dim(&"─".repeat(title_plain.chars().count()))).unwrap();

    render_workspace_and_config(&mut out, report, color);
    #[cfg(feature = "agents")]
    render_agents_and_mcp(&mut out, &report.agents, color);
    render_sandbox(&mut out, &report.sandbox, color);
    render_git_tools(&mut out, &report.git_tools, color);
    render_plugins(&mut out, &report.plugins, color);
    render_grammars(&mut out, &report.grammars, color);
    if !report.log_files.is_empty() {
        render_logs(&mut out, &report.log_files, color);
    }
    render_summary(&mut out, &report.problems, color);

    out
}

fn write_section_header(out: &mut String, title: &str, suffix: Option<&str>, color: CliColor) {
    writeln!(out).unwrap();
    match suffix {
        Some(extra) => {
            writeln!(out, "{}  {}", color.bold(title), color.dim(extra)).unwrap();
        }
        None => {
            writeln!(out, "{}", color.bold(title)).unwrap();
        }
    }
}

fn ok_icon(color: CliColor) -> String {
    color.green("✓")
}

fn warn_icon(color: CliColor) -> String {
    color.yellow("!")
}

fn err_icon(color: CliColor) -> String {
    color.red("✗")
}

fn muted_icon(color: CliColor) -> String {
    color.dim("–")
}

fn label(name: &str, color: CliColor) -> String {
    color.dim(&format!("{name:<LABEL_WIDTH$}"))
}

fn render_workspace_and_config(out: &mut String, report: &DoctorReport, color: CliColor) {
    write_section_header(out, "Workspace & Config", None, color);

    let (ws_icon, ws_badge) = match report.workspace_trust {
        WorkspaceTrustState::Trusted => (ok_icon(color), color.green("(trusted)")),
        WorkspaceTrustState::Untrusted => (err_icon(color), color.red("(untrusted)")),
        WorkspaceTrustState::Undecided => (
            warn_icon(color),
            format!("{} {}", color.yellow("(trust undecided)"), color.dim("— run `ee trust`")),
        ),
    };
    writeln!(
        out,
        "  {ws_icon} {}  {}  {ws_badge}",
        label("Workspace", color),
        report.workspace.display()
    )
    .unwrap();

    if let Some(explicit) = &report.explicit_config {
        if explicit.exists {
            writeln!(
                out,
                "  {} {}  {}  {}",
                ok_icon(color),
                label("Config", color),
                explicit.path.display(),
                color.dim("(--config)")
            )
            .unwrap();
        } else {
            writeln!(
                out,
                "  {} {}  {}  {}",
                warn_icon(color),
                label("Config", color),
                explicit.path.display(),
                color.yellow("(not found)")
            )
            .unwrap();
        }
    } else if report.loaded_configs.is_empty() {
        writeln!(
            out,
            "  {} {}  {}",
            muted_icon(color),
            label("Config", color),
            color.dim("using defaults (no config file loaded)")
        )
        .unwrap();
    } else {
        for (idx, entry) in report.loaded_configs.iter().enumerate() {
            let lbl = if idx == 0 { label("Config", color) } else { " ".repeat(LABEL_WIDTH) };
            writeln!(
                out,
                "  {} {lbl}  {}  {}",
                ok_icon(color),
                entry.path.display(),
                color.dim(&format!("({})", entry.label))
            )
            .unwrap();
        }
    }
}

#[cfg(feature = "agents")]
fn render_agents_and_mcp(out: &mut String, agents: &AgentsSection, color: CliColor) {
    write_section_header(out, "Agents & MCP", None, color);

    let sub_indent = " ".repeat(LABEL_WIDTH + 6);

    if !agents.enabled {
        writeln!(
            out,
            "  {} {}  {}",
            muted_icon(color),
            label("Agents", color),
            color.dim("disabled in config")
        )
        .unwrap();
    } else if agents.servers.is_empty() {
        writeln!(
            out,
            "  {} {}  {} {} {}",
            warn_icon(color),
            label("Agents", color),
            color.yellow("none configured"),
            color.dim("— press Ctrl-K in editor or run"),
            color.cyan("`ee agent setup`")
        )
        .unwrap();
    } else {
        let count_label = if agents.servers.len() == 1 { "1 configured" } else { "" };
        let count_owned;
        let count_str = if count_label.is_empty() {
            count_owned = format!("{} configured", agents.servers.len());
            count_owned.as_str()
        } else {
            count_label
        };
        let default_note = agents
            .default_agent
            .as_deref()
            .map(|id| format!("  {}", color.dim(&format!("(default: {id})"))))
            .unwrap_or_default();
        writeln!(
            out,
            "  {} {}  {count_str}{default_note}",
            ok_icon(color),
            label("Agents", color),
        )
        .unwrap();

        let id_width =
            agents.servers.iter().map(|s| s.id.chars().count()).max().unwrap_or(0).clamp(1, 20);
        for server in &agents.servers {
            let padding = " ".repeat(id_width.saturating_sub(server.id.chars().count()));
            let mut tags = Vec::new();
            if server.is_default {
                tags.push(color.green("default"));
            }
            tags.push(color.dim(server.scope));
            tags.push(color.dim(&server.protocol));
            let runtime = if server.runtime_details.is_empty() {
                String::new()
            } else {
                format!("  {}", color.cyan(&server.runtime_details.join(", ")))
            };
            writeln!(
                out,
                "{sub_indent}• {}{padding}  {}  ({}){runtime}",
                color.bold(&server.id),
                color.dim(&server.command),
                tags.join(", ")
            )
            .unwrap();
        }
    }

    // MCP servers (only shown when configured)
    if !agents.mcp_servers.is_empty() {
        let all_trusted =
            agents.mcp_servers.iter().all(|server| server.trust == McpTrustState::Trusted);
        let any_unreadable =
            agents.mcp_servers.iter().any(|server| server.trust == McpTrustState::Unreadable);
        let icon = if any_unreadable {
            err_icon(color)
        } else if all_trusted {
            ok_icon(color)
        } else {
            warn_icon(color)
        };
        let noun = if agents.mcp_servers.len() == 1 { "server" } else { "servers" };
        let proxy = if agents.mcp_proxy_enabled { "proxy on" } else { "proxy off" };
        writeln!(
            out,
            "  {icon} {}  {} {noun}  {}",
            label("MCP", color),
            agents.mcp_servers.len(),
            color.dim(&format!("({proxy})"))
        )
        .unwrap();

        let id_width =
            agents.mcp_servers.iter().map(|s| s.id.chars().count()).max().unwrap_or(0).clamp(1, 20);
        for server in &agents.mcp_servers {
            let padding = " ".repeat(id_width.saturating_sub(server.id.chars().count()));
            let status = match server.trust {
                McpTrustState::Trusted => color.green("trusted"),
                McpTrustState::NotTrusted => format!(
                    "{} {}",
                    color.yellow("not trusted"),
                    color.dim(&format!("— run `ee agent mcp trust {}`", server.id))
                ),
                McpTrustState::Unreadable => color.red("trust store unreadable"),
            };
            writeln!(out, "{sub_indent}• {}{padding}  {status}", color.bold(&server.id)).unwrap();
        }
    }

    // Middleware (only shown when files exist)
    if !agents.middleware.is_empty() {
        let has_invalid = agents
            .middleware
            .iter()
            .any(|entry| matches!(entry.status, MiddlewareFileStatus::Invalid(_)));
        let has_gated = agents
            .middleware
            .iter()
            .any(|entry| matches!(entry.status, MiddlewareFileStatus::TrustGated));
        let icon = if has_invalid {
            err_icon(color)
        } else if has_gated {
            warn_icon(color)
        } else {
            ok_icon(color)
        };
        let effective = agents.middleware_effective.as_deref().unwrap_or("none");
        writeln!(out, "  {icon} {}  {}", label("Middleware", color), effective).unwrap();
        for entry in &agents.middleware {
            match &entry.status {
                MiddlewareFileStatus::Valid(_) => {
                    writeln!(
                        out,
                        "{sub_indent}• {}  {}",
                        entry.path.display(),
                        color.dim(&format!("({})", entry.scope))
                    )
                    .unwrap();
                }
                MiddlewareFileStatus::TrustGated => {
                    writeln!(
                        out,
                        "{sub_indent}• {}  {}",
                        entry.path.display(),
                        color.yellow(&format!("({}, waiting on workspace trust)", entry.scope))
                    )
                    .unwrap();
                }
                MiddlewareFileStatus::Invalid(error) => {
                    writeln!(
                        out,
                        "{sub_indent}• {}  {}",
                        entry.path.display(),
                        color.red(&format!("({}, invalid: {error})", entry.scope))
                    )
                    .unwrap();
                }
            }
        }
    }

    // Legacy config deprecation notes (only shown when files exist)
    for entry in &agents.legacy_configs {
        writeln!(
            out,
            "  {} {}  {}  {}",
            warn_icon(color),
            label("Legacy", color),
            entry.path.display(),
            color.yellow(&format!(
                "deprecated — move {} into [agents.servers.<id>]",
                entry.replacement
            ))
        )
        .unwrap();
    }
}

fn render_sandbox(out: &mut String, sandbox: &SandboxEntry, color: CliColor) {
    write_section_header(out, "Sandbox", None, color);

    let policy = match (sandbox.terminal_mode, sandbox.agent_process_mode) {
        (Some(term), Some(proc_mode)) => {
            format!("  {}", color.dim(&format!("(terminal: {term}, agent process: {proc_mode})")))
        }
        _ => String::new(),
    };

    if sandbox.available {
        writeln!(
            out,
            "  {} {}  {}{policy}",
            ok_icon(color),
            label("Backend", color),
            color.green(&format!("{} ready", sandbox.backend)),
        )
        .unwrap();
    } else {
        writeln!(
            out,
            "  {} {}  {}{policy}",
            warn_icon(color),
            label("Backend", color),
            color.yellow(&format!("{} unavailable", sandbox.backend)),
        )
        .unwrap();
        let detail_indent = " ".repeat(LABEL_WIDTH + 6);
        if let Some(detail) = &sandbox.detail {
            writeln!(out, "{detail_indent}{}", color.dim(detail)).unwrap();
        }
        if sandbox.linux_hint {
            writeln!(
                out,
                "{detail_indent}{}",
                color.dim(
                    "Ubuntu 23.10+: install bubblewrap and the bwrap-userns-restrict AppArmor profile"
                )
            )
            .unwrap();
        }
        if sandbox.setuid {
            writeln!(
                out,
                "{detail_indent}{}",
                color.dim("setuid bwrap is rejected; install the non-setuid bubblewrap package")
            )
            .unwrap();
        }
    }
}

fn render_git_tools(out: &mut String, status: &crate::git_tools::GitToolsStatus, color: CliColor) {
    write_section_header(out, "Git tools", None, color);
    let row = |out: &mut String, name: &str, value: Option<&str>, expected: &str| {
        let (icon, rendered) = match value {
            Some(value) if value == expected => (ok_icon(color), color.green(value)),
            Some(value) => (warn_icon(color), color.yellow(value)),
            None => (muted_icon(color), color.dim("unset")),
        };
        writeln!(out, "  {icon} {}  {rendered}", label(name, color)).unwrap();
    };
    row(out, "diff.tool", status.diff_tool.as_deref(), "ee");
    row(out, "difftool", status.difftool_cmd.as_deref(), crate::git_tools::GIT_DIFF_TOOL_CMD);
    row(
        out,
        "diff trust",
        status.difftool_trust_exit_code.map(|value| if value { "true" } else { "false" }),
        "true",
    );
    row(out, "merge.tool", status.merge_tool.as_deref(), "ee");
    row(out, "mergetool", status.mergetool_cmd.as_deref(), crate::git_tools::GIT_MERGE_TOOL_CMD);
    row(
        out,
        "merge trust",
        status.mergetool_trust_exit_code.map(|value| if value { "true" } else { "false" }),
        "true",
    );
    if status.configured() {
        writeln!(
            out,
            "  {} {}",
            ok_icon(color),
            color.dim("ready for `git difftool`, `git difftool --dir-diff`, and `git mergetool`")
        )
        .unwrap();
    } else {
        writeln!(
            out,
            "  {} {}",
            warn_icon(color),
            color.dim("install with `ee config git-tools --install`")
        )
        .unwrap();
    }
}

fn render_plugins(out: &mut String, plugins: &PluginsSection, color: CliColor) {
    let suffix =
        (!plugins.available.is_empty()).then(|| format!("({} available)", plugins.available.len()));
    write_section_header(out, "Plugins", suffix.as_deref(), color);

    if let Some(error) = &plugins.error {
        writeln!(out, "  {} {}", err_icon(color), color.red(&format!("discovery failed: {error}")))
            .unwrap();
        return;
    }

    if plugins.available.is_empty() {
        writeln!(out, "  {} {}", muted_icon(color), color.dim("None available")).unwrap();
        return;
    }

    let name_width = plugins
        .available
        .iter()
        .map(|row| row.name.chars().count())
        .max()
        .unwrap_or(0)
        .clamp(1, 24);
    for row in &plugins.available {
        let padding = " ".repeat(name_width.saturating_sub(row.name.chars().count()));
        writeln!(
            out,
            "  {} {}{padding}  {}  {}",
            ok_icon(color),
            color.bold(&row.name),
            color.cyan(&format!("v{}", row.version)),
            color.dim(&format!("({}, {})", row.runtime, row.activation))
        )
        .unwrap();
    }
}

fn render_grammars(out: &mut String, grammars: &[AvailableGrammar], color: CliColor) {
    let suffix = (!grammars.is_empty()).then(|| format!("({} available)", grammars.len()));
    write_section_header(out, "Grammars", suffix.as_deref(), color);

    if grammars.is_empty() {
        writeln!(
            out,
            "  {} {}  {}",
            muted_icon(color),
            color.dim("None available"),
            color.dim("(run `ee runtime install <language>` to add syntax support)")
        )
        .unwrap();
        return;
    }

    let name_width =
        grammars.iter().map(|g| g.display_name.chars().count()).max().unwrap_or(0).clamp(1, 18);
    for grammar in grammars {
        let padding = " ".repeat(name_width.saturating_sub(grammar.display_name.chars().count()));
        let icon =
            if grammar.errored_queries.is_empty() { ok_icon(color) } else { warn_icon(color) };
        let queries = if grammar.loaded_queries.is_empty() {
            color.dim("grammar loaded")
        } else {
            color.dim(&grammar.loaded_queries.join(", "))
        };
        if grammar.errored_queries.is_empty() {
            writeln!(out, "  {icon} {}{padding}  {queries}", color.bold(&grammar.display_name))
                .unwrap();
        } else {
            writeln!(
                out,
                "  {icon} {}{padding}  {queries}  {}",
                color.bold(&grammar.display_name),
                color.red(&format!("(query error: {})", grammar.errored_queries.join(", ")))
            )
            .unwrap();
        }
    }
}

fn render_logs(out: &mut String, logs: &[LogFileEntry], color: CliColor) {
    write_section_header(out, "Logs", None, color);
    for entry in logs {
        writeln!(
            out,
            "  {} {}  {}",
            color.dim("•"),
            entry.path.display(),
            color.dim(&format!("({})", entry.label))
        )
        .unwrap();
    }
}

fn render_summary(out: &mut String, problems: &[String], color: CliColor) {
    writeln!(out).unwrap();
    if problems.is_empty() {
        writeln!(out, "{} {}", color.bold_green("✓"), color.bold_green("No problems detected."))
            .unwrap();
    } else {
        let noun = if problems.len() == 1 { "problem" } else { "problems" };
        writeln!(
            out,
            "{} {}",
            color.bold_red("✗"),
            color.bold_red(&format!("{} {noun} detected:", problems.len()))
        )
        .unwrap();
        for problem in problems {
            writeln!(out, "  {} {}", color.red("•"), problem).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language_cmd::collect_available_grammars;
    use xi_core_lib::runtime_loader::{
        RuntimeGrammarHealth, RuntimeLanguageQuerySummary, RuntimeQueryHealth,
        RuntimeQueryHealthReport, RuntimeQueryKind,
    };

    fn sample_report() -> DoctorReport {
        DoctorReport {
            workspace: PathBuf::from("/workspace/demo"),
            workspace_trust: WorkspaceTrustState::Trusted,
            explicit_config: None,
            loaded_configs: vec![LoadedConfigEntry {
                path: PathBuf::from("/workspace/demo/.ee.toml"),
                label: String::from("workspace"),
            }],
            #[cfg(feature = "agents")]
            agents: AgentsSection {
                enabled: true,
                default_agent: Some(String::from("opencode")),
                servers: vec![AgentServerEntry {
                    id: String::from("opencode"),
                    is_default: true,
                    scope: "user",
                    command: String::from("ee-agent-opencode"),
                    protocol: String::from("auto"),
                    runtime_details: vec![String::from("model=gpt-5")],
                }],
                mcp_proxy_enabled: true,
                mcp_servers: vec![McpServerEntry {
                    id: String::from("atlas"),
                    trust: McpTrustState::Trusted,
                }],
                middleware: Vec::new(),
                middleware_effective: None,
                legacy_configs: Vec::new(),
            },
            sandbox: SandboxEntry {
                backend: "seatbelt",
                available: true,
                detail: None,
                setuid: false,
                linux_hint: false,
                terminal_mode: Some("granted"),
                agent_process_mode: Some("off"),
                summary: String::from("seatbelt available (/usr/bin/sandbox-exec)"),
            },
            git_tools: crate::git_tools::GitToolsStatus {
                diff_tool: Some(String::from("ee")),
                merge_tool: Some(String::from("ee")),
                difftool_cmd: Some(String::from(crate::git_tools::GIT_DIFF_TOOL_CMD)),
                difftool_trust_exit_code: Some(true),
                mergetool_cmd: Some(String::from(crate::git_tools::GIT_MERGE_TOOL_CMD)),
                mergetool_trust_exit_code: Some(true),
            },
            plugins: PluginsSection {
                available: vec![PluginListRow {
                    name: String::from("xi-lsp-plugin"),
                    version: String::from("0.2.0"),
                    runtime: String::from("native"),
                    activation: String::from("startup"),
                    origin: Some(PathBuf::from("/plugins/xi-lsp-plugin/manifest.toml")),
                    health: "loaded",
                }],
                error: None,
            },
            grammars: vec![AvailableGrammar {
                language_id: String::from("rust"),
                display_name: String::from("Rust"),
                loaded_queries: vec![String::from("highlights"), String::from("folds")],
                errored_queries: Vec::new(),
            }],
            log_files: Vec::new(),
            problems: Vec::new(),
        }
    }

    #[test]
    fn render_plain_is_organized_concise_and_has_no_ansi_codes() {
        let rendered = render_doctor_report(&sample_report(), CliColor::plain());

        assert!(!rendered.contains('\x1b'), "plain render must not emit ANSI escapes: {rendered}");
        assert!(rendered.contains("Workspace & Config"), "{rendered}");
        assert!(rendered.contains("Sandbox"), "{rendered}");
        assert!(rendered.contains("Plugins  (1 available)"), "{rendered}");
        assert!(rendered.contains("xi-lsp-plugin"), "{rendered}");
        assert!(rendered.contains("Grammars  (1 available)"), "{rendered}");
        assert!(rendered.contains("Rust"), "{rendered}");
        assert!(rendered.contains("highlights, folds"), "{rendered}");
        assert!(rendered.contains("No problems detected."), "{rendered}");
        // Absent logs and absent middleware must not add empty noise sections.
        assert!(!rendered.contains("\nLogs\n"), "{rendered}");
        assert!(!rendered.contains("Middleware"), "{rendered}");
        // Sandbox must appear once (never duplicated).
        assert_eq!(rendered.matches("seatbelt").count(), 1, "{rendered}");
    }

    #[test]
    fn render_colored_emits_ansi_highlighting() {
        let rendered = render_doctor_report(&sample_report(), CliColor::with_enabled(true));
        assert!(rendered.contains("\x1b[1;36mee doctor\x1b[0m"), "{rendered}");
        assert!(rendered.contains("\x1b[32m✓\x1b[0m"), "{rendered}");
        assert!(rendered.contains("\x1b[1;32mNo problems detected.\x1b[0m"), "{rendered}");
    }

    #[test]
    fn render_includes_logs_section_only_when_log_files_exist() {
        let mut report = sample_report();
        report
            .log_files
            .push(LogFileEntry { path: PathBuf::from("/workspace/demo/ee.log"), label: "editor" });

        let rendered = render_doctor_report(&report, CliColor::plain());
        assert!(rendered.contains("\nLogs\n"), "{rendered}");
        assert!(rendered.contains("/workspace/demo/ee.log  (editor)"), "{rendered}");
        assert!(!rendered.contains("not found"), "{rendered}");
    }

    #[test]
    fn render_shows_empty_states_cleanly_for_missing_plugins_and_grammars() {
        let mut report = sample_report();
        report.loaded_configs.clear();
        report.plugins.available.clear();
        report.grammars.clear();

        let rendered = render_doctor_report(&report, CliColor::plain());
        assert!(rendered.contains("using defaults (no config file loaded)"), "{rendered}");
        assert!(rendered.contains("Plugins\n  – None available"), "{rendered}");
        assert!(rendered.contains("Grammars\n  – None available"), "{rendered}");
        assert!(rendered.contains("ee runtime install <language>"), "{rendered}");
    }

    #[test]
    fn collect_available_grammars_hides_missing_grammars_and_missing_queries() {
        let diagnostics = vec![
            RuntimeLanguageQuerySummary {
                language_name: String::from("ansible"),
                display_name: String::from("Ansible"),
                grammar_status: RuntimeGrammarHealth::Missing,
                query_reports: vec![RuntimeQueryHealthReport {
                    kind: RuntimeQueryKind::Highlights,
                    status: RuntimeQueryHealth::Error(String::from("missing grammar")),
                    source_paths: Vec::new(),
                }],
            },
            RuntimeLanguageQuerySummary {
                language_name: String::from("rust"),
                display_name: String::from("Rust"),
                grammar_status: RuntimeGrammarHealth::Loaded,
                query_reports: vec![
                    RuntimeQueryHealthReport {
                        kind: RuntimeQueryKind::Highlights,
                        status: RuntimeQueryHealth::Loaded,
                        source_paths: Vec::new(),
                    },
                    RuntimeQueryHealthReport {
                        kind: RuntimeQueryKind::Locals,
                        status: RuntimeQueryHealth::Missing,
                        source_paths: Vec::new(),
                    },
                    RuntimeQueryHealthReport {
                        kind: RuntimeQueryKind::Tags,
                        status: RuntimeQueryHealth::Unsupported,
                        source_paths: Vec::new(),
                    },
                ],
            },
        ];

        let available = collect_available_grammars(&diagnostics);
        assert_eq!(available.len(), 1);
        assert_eq!(available[0].display_name, "Rust");
        assert_eq!(available[0].loaded_queries, vec!["highlights"]);
        assert!(available[0].errored_queries.is_empty());
    }

    #[test]
    fn render_surfaces_problems_in_summary_footer() {
        let mut report = sample_report();
        report.problems.push(String::from("middleware configuration is invalid"));

        let rendered = render_doctor_report(&report, CliColor::plain());
        assert!(rendered.contains("1 problem detected:"), "{rendered}");
        assert!(rendered.contains("• middleware configuration is invalid"), "{rendered}");
        assert!(!rendered.contains("No problems detected."), "{rendered}");
    }
}
